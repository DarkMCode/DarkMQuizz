//! Pokémon (PokéAPI) : **toutes** les espèces. Pas de votes : notoriété = les
//! visites Wikipédia (toutes langues) de leur élément Wikidata. Sous-ensembles :
//! génération et type (les critères du jeu). Revu chaque mois.

use std::collections::HashMap;

use serde_json::json;

use crate::{db::Item, geo::views_of, http, time_left, views, wd, Ctx, Res, Stop};

const API: &str = "https://pokeapi.co/api/v2";

pub fn check() -> Result<(), String> {
    let json = http::get_json(&format!("{API}/pokemon-species?limit=1"), &[])?;
    if json["count"].as_u64().unwrap_or(0) > 0 {
        Ok(())
    } else {
        Err("PokéAPI : réponse inattendue".into())
    }
}

/// « https://pokeapi.co/api/v2/generation/1/ » → 1.
fn last_number(url: &str) -> Option<u32> {
    url.trim_end_matches('/').rsplit('/').next()?.parse().ok()
}

fn name_in(names: &serde_json::Value, lang: &str) -> Option<String> {
    names
        .as_array()?
        .iter()
        .find(|n| n["language"]["name"].as_str() == Some(lang))
        .and_then(|n| n["name"].as_str())
        .map(str::to_owned)
}

/// Éléments Wikidata des Pokémon, par nom anglais.
fn wikidata_items(english: &[String]) -> Result<HashMap<String, u32>, String> {
    let mut out = HashMap::new();
    for chunk in english.chunks(300) {
        let list: Vec<String> = chunk
            .iter()
            .map(|n| format!("\"{}\"@en", n.replace('"', "\\\"")))
            .collect();
        let rows = wd::query_all(
            &format!(
                "SELECT ?n ?i WHERE {{ VALUES ?n {{ {} }} ?i rdfs:label ?n ; wdt:P1685 [] . }}",
                list.join(" ")
            ),
            "Pokémon",
        )?;
        for r in rows {
            if let (Some(n), Some(i)) = (r.get("n"), r.get("i").and_then(|v| wd::qid(v))) {
                out.insert(n.clone(), i);
            }
        }
    }
    Ok(out)
}

pub fn build(ctx: &mut Ctx) -> Res {
    let step = format!("pokemon:{}-{:02}", ctx.year, ctx.month);
    if ctx.db.done(&step)? {
        println!("Déjà à jour ce mois-ci.");
        return Ok(());
    }
    if !views::views_path().exists() {
        // Notoriété = visites Wikipédia : on attend qu'elles soient calculées.
        println!("En attente des visites Wikipédia (premiers lancements).");
        return Err(Stop::Time);
    }
    let list = http::get_json(&format!("{API}/pokemon-species?limit=100000"), &[])?;
    let species: Vec<u32> = list["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| last_number(s["url"].as_str()?))
        .collect();
    println!("Espèces : {}", species.len());
    struct Found {
        id: u32,
        fr: String,
        en: String,
        generation: u32,
        types: Vec<String>,
        artwork: String,
        cry: String,
    }
    let mut found = Vec::with_capacity(species.len());
    for (i, id) in species.iter().enumerate() {
        time_left()?;
        let s = http::get_json(&format!("{API}/pokemon-species/{id}"), &[])?;
        let en = name_in(&s["names"], "en").unwrap_or_default();
        let fr = name_in(&s["names"], "fr").unwrap_or_else(|| en.clone());
        let generation = s["generation"]["url"]
            .as_str()
            .and_then(last_number)
            .unwrap_or(0);
        let default = s["varieties"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["is_default"].as_bool() == Some(true))
            .and_then(|v| v["pokemon"]["url"].as_str())
            .map(str::to_owned);
        let (types, artwork, cry) = match default {
            Some(url) => {
                let p = http::get_json(&url, &[])?;
                let types = p["types"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t["type"]["name"].as_str().map(str::to_owned))
                    .collect();
                let artwork = p["sprites"]["other"]["official-artwork"]["front_default"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let cry = p["cries"]["latest"].as_str().unwrap_or_default().to_owned();
                (types, artwork, cry)
            }
            None => (Vec::new(), String::new(), String::new()),
        };
        if (i + 1) % 100 == 0 {
            println!("  {} / {} espèces", i + 1, species.len());
        }
        found.push(Found {
            id: *id,
            fr,
            en,
            generation,
            types,
            artwork,
            cry,
        });
    }
    let english: Vec<String> = found
        .iter()
        .map(|f| f.en.clone())
        .filter(|e| !e.is_empty())
        .collect();
    let wikidata = wikidata_items(&english)?;
    let views = views::load()?;
    let mut items = Vec::new();
    for f in &found {
        if f.fr.is_empty() {
            continue;
        }
        let qid = wikidata.get(&f.en).copied();
        let notoriety = qid.map(|q| views_of(&views, q)).unwrap_or(0);
        let data = json!({
            "nom_en": f.en,
            "generation": f.generation,
            "types": f.types,
            "cri": f.cry,
            "wikidata": qid.map(|q| format!("Q{q}")),
        })
        .to_string();
        let types: Vec<&str> = if f.types.is_empty() {
            vec!["aucun"]
        } else {
            f.types.iter().map(String::as_str).collect()
        };
        for t in types {
            items.push(Item {
                theme: "pokemon",
                subset: format!("generation={};type={t}", f.generation),
                id: f.id.to_string(),
                name: f.fr.clone(),
                notoriety,
                link: f.artwork.clone(),
                data: data.clone(),
            });
        }
    }
    ctx.db.save_step(&step, &items)?;
    Ok(())
}
