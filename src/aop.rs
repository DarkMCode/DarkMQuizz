//! Fromages, vins et autres produits AOP / IGP (registre officiel européen
//! eAmbrosia) : **toutes** les appellations enregistrées. Notoriété : les
//! visites Wikipédia de leur élément Wikidata (retrouvé par le nom). Région
//! (France) : d'après Wikidata. Sous-ensembles : type, pays et région.
//! Revu chaque mois.

use std::collections::HashMap;

use serde_json::json;

use crate::{db::Item, geo::views_of, http, time_left, views, wd, Ctx, Res, Stop};

const API: &str = "https://webgate.ec.europa.eu/eambrosia-api/api/v1/geographical-indications";

pub fn check() -> Result<(), String> {
    let json = http::get_json(&format!("{API}/EUGI00000001005"), &[])?;
    if json["protectedNames"]
        .as_array()
        .is_some_and(|n| !n.is_empty())
    {
        Ok(())
    } else {
        Err("eAmbrosia : réponse inattendue".into())
    }
}

/// Type de produit, d'après la nomenclature douanière (0406 = fromages…).
fn kind(gi: &serde_json::Value) -> &'static str {
    let cn: Vec<&str> = gi["cnClassification"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["cnText"].as_str())
        .collect();
    if cn.iter().any(|c| c.starts_with("0406")) {
        return "fromage";
    }
    match gi["productType"].as_str().unwrap_or_default() {
        "WINE" => "vin",
        "SPIRIT_DRINK" => "spiritueux",
        "AROMATISED_WINE" => "vin_aromatise",
        _ => "autre_produit",
    }
}

/// Élément Wikidata et région (code INSEE) des appellations françaises,
/// retrouvés par leur nom.
fn french(names: &[String]) -> Result<HashMap<String, (u32, String)>, String> {
    let mut out = HashMap::new();
    // Par lots, coupés en deux s'ils prennent trop de temps.
    let mut stack: Vec<&[String]> = names.chunks(100).collect();
    while let Some(chunk) = stack.pop() {
        let list: Vec<String> = chunk
            .iter()
            .map(|n| format!("\"{}\"@fr", n.replace('"', "\\\"")))
            .collect();
        let rows = wd::query(&format!(
            "SELECT ?n ?i (SAMPLE(?code) AS ?c) WHERE {{ VALUES ?n {{ {} }} \
                 ?i rdfs:label ?n . \
                 ?i (wdt:P31|wdt:P279)/wdt:P279* ?k . VALUES ?k {{ wd:Q2095 wd:Q40050 }} \
                 OPTIONAL {{ ?i (wdt:P131|wdt:P276|wdt:P1071)/wdt:P131* ?r . \
                            ?r wdt:P2585 ?code . FILTER NOT EXISTS {{ ?r wdt:P576 [] }} }} \
                 }} GROUP BY ?n ?i",
            list.join(" ")
        ))?;
        let rows = match rows {
            Some(rows) => rows,
            None if chunk.len() > 1 => {
                let (a, b) = chunk.split_at(chunk.len() / 2);
                stack.push(a);
                stack.push(b);
                continue;
            }
            // Un nom seul trop long à chercher : appellation sans élément.
            None => continue,
        };
        for r in rows {
            if let (Some(n), Some(i)) = (r.get("n"), r.get("i").and_then(|v| wd::qid(v))) {
                let code = r.get("c").cloned().unwrap_or_default();
                out.entry(n.clone()).or_insert((i, code));
            }
        }
    }
    Ok(out)
}

pub fn build(ctx: &mut Ctx) -> Res {
    let step = format!("aop:{}-{:02}", ctx.year, ctx.month);
    if ctx.db.done(&step)? {
        println!("Déjà à jour ce mois-ci.");
        return Ok(());
    }
    if !views::views_path().exists() {
        // Notoriété = visites Wikipédia : on attend qu'elles soient calculées.
        println!("En attente des visites Wikipédia (premiers lancements).");
        return Err(Stop::Time);
    }
    let json = http::get_json(API, &[])?;
    let list: Vec<serde_json::Value> = json
        .as_array()
        .cloned()
        .or_else(|| json["content"].as_array().cloned())
        .ok_or("eAmbrosia : liste illisible")?;
    let registered: Vec<&serde_json::Value> = list
        .iter()
        .filter(|g| {
            g["status"].as_str() == Some("registered") && g["removedFlag"].as_bool() != Some(true)
        })
        .collect();
    println!("Appellations enregistrées : {}", registered.len());
    let fr_names: Vec<String> = registered
        .iter()
        .filter(|g| {
            g["countries"]
                .as_array()
                .is_some_and(|c| c.iter().any(|x| x.as_str() == Some("FR")))
        })
        .filter_map(|g| g["protectedNames"][0].as_str().map(str::to_owned))
        .collect();
    time_left()?;
    let found = french(&fr_names)?;
    let views = views::load()?;
    let mut items = Vec::new();
    for g in registered {
        let (Some(id), Some(name)) = (g["giIdentifier"].as_str(), g["protectedNames"][0].as_str())
        else {
            continue;
        };
        let countries: Vec<&str> = g["countries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str())
            .collect();
        let (qid, region) = match found.get(name) {
            Some((q, code)) if !code.is_empty() => (Some(*q), code.clone()),
            Some((q, _)) => (Some(*q), "inconnue".to_owned()),
            None if countries.contains(&"FR") => (None, "inconnue".to_owned()),
            None => (None, "hors-france".to_owned()),
        };
        let data = json!({
            "autres_noms": g["protectedNames"].as_array().map(|n| n.iter().skip(1).collect::<Vec<_>>()),
            "signe": g["giType"].as_str(),
            "dossier": g["fileNumber"].as_str(),
            "protection": g["euProtectionDate"].as_str(),
            "pays": countries,
            "wikidata": qid.map(|q| format!("Q{q}")),
        })
        .to_string();
        for country in if countries.is_empty() {
            vec!["inconnu"]
        } else {
            countries.clone()
        } {
            items.push(Item {
                theme: "aop",
                subset: format!(
                    "type={};pays={};region={region}",
                    kind(g),
                    country.to_lowercase()
                ),
                id: id.to_owned(),
                name: name.to_owned(),
                notoriety: qid.map(|q| views_of(&views, q)).unwrap_or(0),
                link: String::new(),
                data: data.clone(),
            });
        }
    }
    ctx.db.save_step(&step, &items)?;
    Ok(())
}
