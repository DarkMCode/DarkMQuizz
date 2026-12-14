//! Fromages, vins et autres produits AOP / IGP (registre officiel européen
//! eAmbrosia) : **toutes** les appellations enregistrées. Notoriété : les
//! visites Wikipédia de leur élément Wikidata (retrouvé par le nom). Région
//! (France) : d'après la liste officielle de l'INAO (data.gouv.fr : communes
//! de l'aire géographique de chaque AOC/AOP et IGP), sinon Wikidata ; une
//! appellation sur plusieurs régions est dans chacune. Sous-ensembles :
//! type, pays et région. Revu chaque mois.

use std::collections::{BTreeSet, HashMap};

use serde_json::json;

use crate::{db::Item, geo::views_of, http, time_left, views, wd, Ctx, Res, Stop};

const API: &str = "https://webgate.ec.europa.eu/eambrosia-api/api/v1/geographical-indications";
/// Jeux de données de l'INAO sur data.gouv.fr : communes des aires
/// géographiques des AOC/AOP, puis des IGP.
const INAO_DATASETS: &[&str] = &[
    "aires-geographiques-des-aoc-aop",
    "aire-geographique-des-igp",
];

/// Région (code INSEE) d'un département (2 premiers caractères du code de
/// commune, 3 pour l'outre-mer).
fn region_of_department(dep: &str) -> Option<&'static str> {
    Some(match dep {
        "75" | "77" | "78" | "91" | "92" | "93" | "94" | "95" => "11",
        "18" | "28" | "36" | "37" | "41" | "45" => "24",
        "21" | "25" | "39" | "58" | "70" | "71" | "89" | "90" => "27",
        "14" | "27" | "50" | "61" | "76" => "28",
        "02" | "59" | "60" | "62" | "80" => "32",
        "08" | "10" | "51" | "52" | "54" | "55" | "57" | "67" | "68" | "88" => "44",
        "44" | "49" | "53" | "72" | "85" => "52",
        "22" | "29" | "35" | "56" => "53",
        "16" | "17" | "19" | "23" | "24" | "33" | "40" | "47" | "64" | "79" | "86" | "87" => "75",
        "09" | "11" | "12" | "30" | "31" | "32" | "34" | "46" | "48" | "65" | "66" | "81"
        | "82" => "76",
        "01" | "03" | "07" | "15" | "26" | "38" | "42" | "43" | "63" | "69" | "73" | "74" => "84",
        "04" | "05" | "06" | "13" | "83" | "84" => "93",
        "2A" | "2B" | "20" => "94",
        "971" => "01",
        "972" => "02",
        "973" => "03",
        "974" => "04",
        "976" => "06",
        _ => return None,
    })
}

/// Région d'un code de commune INSEE (« 01001 », « 2A004 », « 97101 »).
fn region_of_commune(code: &str) -> Option<&'static str> {
    let code = code.trim();
    let dep = if code.starts_with("97") {
        code.get(..3)?
    } else {
        code.get(..2)?
    };
    region_of_department(dep)
}

/// Nom comparable : minuscules, sans accents, lettres et chiffres séparés
/// par une seule espace (« Comté » = « COMTE » ; « Côtes-du-Rhône » =
/// « cotes du rhone »).
fn comparable(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            'œ' => {
                out.push('o');
                'e'
            }
            'æ' => {
                out.push('a');
                'e'
            }
            c => c,
        };
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim_end().to_owned()
}

/// Champs d'une ligne CSV (séparateur donné ; guillemets doubles).
fn csv_fields(line: &str, sep: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == sep && !quoted => fields.push(std::mem::take(&mut field)),
            c => field.push(c),
        }
    }
    fields.push(field);
    fields
}

/// Texte d'un fichier : UTF-8, sinon Latin-1 (Windows).
fn decoded(bytes: &[u8]) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    };
    text.trim_start_matches('\u{feff}').to_owned()
}

/// Régions de chaque aire d'un fichier INAO (nom comparable → régions),
/// d'après les colonnes « CI » (code de commune) et « Aire géographique ».
fn parse_inao(text: &str, out: &mut HashMap<String, BTreeSet<String>>) -> Result<usize, String> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("INAO : fichier vide")?;
    let sep = [';', ',', '\t']
        .into_iter()
        .max_by_key(|s| header.matches(*s).count())
        .unwrap_or(';');
    let columns: Vec<String> = csv_fields(header, sep)
        .iter()
        .map(|c| comparable(c))
        .collect();
    let find = |name: &str| columns.iter().position(|c| c == name);
    let (Some(ci), Some(area)) = (find("ci"), find("aire geographique")) else {
        return Err(format!("INAO : colonnes inattendues ({header})"));
    };
    let mut count = 0;
    for line in lines {
        let fields = csv_fields(line, sep);
        let (Some(code), Some(name)) = (fields.get(ci), fields.get(area)) else {
            continue;
        };
        let (Some(region), key) = (region_of_commune(code), comparable(name)) else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        out.entry(key).or_default().insert(region.to_owned());
        count += 1;
    }
    Ok(count)
}

/// Les régions de toutes les aires de l'INAO (AOC/AOP et IGP).
fn inao_regions() -> Result<HashMap<String, BTreeSet<String>>, String> {
    let mut out = HashMap::new();
    for dataset in INAO_DATASETS {
        let info = http::get_json(
            &format!("https://www.data.gouv.fr/api/1/datasets/{dataset}/"),
            &[],
        )?;
        // Le fichier CSV le plus récent du jeu de données.
        let url = info["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| {
                r["format"]
                    .as_str()
                    .is_some_and(|f| f.eq_ignore_ascii_case("csv"))
            })
            .max_by_key(|r| r["last_modified"].as_str().unwrap_or_default().to_owned())
            .and_then(|r| r["url"].as_str())
            .ok_or_else(|| format!("INAO : aucun fichier CSV dans {dataset}"))?
            .to_owned();
        let bytes =
            http::request("GET", &url, &[], http::Body::Empty, true).map_err(|f| f.text(&url))?;
        let count = parse_inao(&decoded(&bytes), &mut out)?;
        println!("INAO ({dataset}) : {count} communes lues");
    }
    Ok(out)
}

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
    // « inao » : régions d'après l'INAO (nouvelle étape, refaite une fois).
    let step = format!("aop:{}-{:02}:inao", ctx.year, ctx.month);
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
    let inao = inao_regions()?;
    let views = views::load()?;
    let mut with_region = 0usize;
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
        let qid = found.get(name).map(|(q, _)| *q);
        // Régions : INAO (tous les noms de l'appellation), sinon Wikidata.
        let regions: Vec<String> = if countries.contains(&"FR") {
            let mut set: BTreeSet<String> = BTreeSet::new();
            for n in g["protectedNames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n.as_str())
            {
                if let Some(r) = inao.get(&comparable(n)) {
                    set.extend(r.iter().cloned());
                }
            }
            if set.is_empty() {
                if let Some((_, code)) = found.get(name).filter(|(_, c)| !c.is_empty()) {
                    set.insert(code.clone());
                }
            }
            if set.is_empty() {
                vec!["inconnue".to_owned()]
            } else {
                with_region += 1;
                set.into_iter().collect()
            }
        } else {
            vec!["hors-france".to_owned()]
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
        let country_list = if countries.is_empty() {
            vec!["inconnu"]
        } else {
            countries.clone()
        };
        for (country, region) in country_list
            .iter()
            .flat_map(|c| regions.iter().map(move |r| (c, r)))
        {
            // Région seulement pour la France (« hors-france » ailleurs).
            let region = if *country == "FR" || region == "hors-france" {
                region.as_str()
            } else {
                "hors-france"
            };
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
    println!("Appellations françaises avec leur région : {with_region}");
    // Le thème est remplacé en entier : les anciennes entrées (région
    // « inconnue »…) ne restent pas.
    ctx.db.replace_theme("aop", &step, &items)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noms_comparables() {
        assert_eq!(comparable("Comté"), "comte");
        assert_eq!(comparable("Côtes-du-Rhône"), "cotes du rhone");
        assert_eq!(comparable("  Bœuf de Chalosse "), "boeuf de chalosse");
    }

    #[test]
    fn regions_des_communes() {
        assert_eq!(region_of_commune("01001"), Some("84"));
        assert_eq!(region_of_commune("2A004"), Some("94"));
        assert_eq!(region_of_commune("97101"), Some("01"));
        assert_eq!(region_of_commune("12203"), Some("76"));
        assert_eq!(region_of_commune("x"), None);
    }

    #[test]
    fn fichier_inao() {
        let text = "\u{feff}CI;Département;Commune;Art;Aire géographique;IDA\n\
                    01001;Ain;Abergement-Clémenciat;L';Beurre de Bresse;2225\n\
                    12203;Aveyron;Roquefort-sur-Soulzon;;Roquefort;1\n\
                    39001;Jura;\"Commune; avec point-virgule\";;Comté;2\n\
                    25001;Doubs;Abbans;;Comté;2\n";
        let mut out = HashMap::new();
        assert_eq!(parse_inao(&decoded(text.as_bytes()), &mut out), Ok(4));
        assert_eq!(out["roquefort"], BTreeSet::from(["76".to_owned()]));
        assert_eq!(out["comte"], BTreeSet::from(["27".to_owned()]));
        assert_eq!(out["beurre de bresse"], BTreeSet::from(["84".to_owned()]));
    }
}
