//! Bandes originales (paquet E du jeu) : pour chaque film, série ou jeu vidéo
//! de la base, l'album Deezer de sa BO officielle, trouvé une fois pour
//! toutes ; le jeu n'a plus qu'à lire un extrait.
//!
//! Chaîne sûre : Wikidata relie l'œuvre (identifiant TMDB ou IGDB) à son
//! album BO (P406) et à l'identifiant MusicBrainz de cet album (P436) →
//! MusicBrainz donne ses codes-barres → Deezer retrouve l'album exact par son
//! code-barres. Thèmes `bo_films`, `bo_series`, `bo_jeux` : identifiant =
//! celui de l'œuvre, lien = numéro de l'album Deezer.
//!
//! Chaque œuvre est cherchée une seule fois (étape `bo:<thème>:<id>`) :
//! seules les nouvelles le sont aux lancements suivants.

use std::collections::{HashMap, HashSet};

use serde_json::json;

use crate::{Ctx, Res, db::Item, http, time_left, wd};

/// (thème des œuvres, propriété Wikidata de leur identifiant, thème des BO).
const KINDS: &[(&str, &str, &str)] = &[
    ("films", "P4947", "bo_films"),
    ("series", "P4983", "bo_series"),
    ("jeux", "P5794", "bo_jeux"),
];

/// Codes-barres essayés au plus par album.
const BARCODES: usize = 3;

pub fn check() -> Result<(), String> {
    http::get_json(
        "https://musicbrainz.org/ws/2/release-group?query=soundtrack&limit=1&fmt=json",
        &[],
    )
    .map(|_| ())
}

pub fn build(ctx: &mut Ctx) -> Res {
    for (works, property, theme) in KINDS {
        // Identifiant Wikidata → identifiant de l'œuvre dans la base (pour les
        // jeux, Wikidata donne le nom court IGDB, gardé dans `data.slug`).
        let known: HashMap<String, String> = if *works == "jeux" {
            slugs(ctx)?
        } else {
            ctx.db
                .ids(works)?
                .into_iter()
                .map(|id| (id.clone(), id))
                .collect()
        };
        let rows = wd::query_all(
            &format!(
                // Ordre imposé : partir des quelques milliers d'œuvres qui ont
                // une BO (P406), pas du million d'œuvres qui ont un
                // identifiant (le serveur dépasserait son temps).
                // Numéro Deezer de l'album (P2723) quand Wikidata le connaît :
                // MusicBrainz n'est alors pas nécessaire.
                "SELECT ?ext ?rg ?dz WHERE {{ hint:Query hint:optimizer \"None\" . \
                 ?w wdt:P406 ?album . ?album wdt:P436 ?rg . ?w wdt:{property} ?ext . \
                 OPTIONAL {{ ?album wdt:P2723 ?dz . }} }}"
            ),
            &format!("BO ({works})"),
        )?;
        let have: HashSet<String> = ctx.db.ids(theme)?.into_iter().collect();
        let mut todo: Vec<(String, String, Option<String>)> = rows
            .iter()
            .filter_map(|r| {
                Some((
                    known.get(r.get("ext")?)?.clone(),
                    r.get("rg")?.clone(),
                    r.get("dz").cloned(),
                ))
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|(ext, _, dz)| {
                // Pas encore cherchée, ou cherchée sans succès alors que
                // Wikidata donne maintenant son album Deezer.
                !ctx.db.done(&format!("bo:{theme}:{ext}")).unwrap_or(false)
                    || (dz.is_some()
                        && !have.contains(ext)
                        && !ctx
                            .db
                            .done(&format!("bo-deezer:{theme}:{ext}"))
                            .unwrap_or(false))
            })
            .collect();
        // Celles dont Wikidata donne l'album Deezer d'abord (immédiates).
        todo.sort_by_key(|(_, _, dz)| dz.is_none());
        println!("BO ({works}) : {} à chercher", todo.len());
        let total = todo.len();
        let mut done_count = 0usize;
        let mut found = 0usize;
        // 1. Album Deezer donné par Wikidata : une seule vérification Deezer.
        let mut by_barcode: Vec<(String, String, bool)> = Vec::new();
        for (ext, rg, dz) in &todo {
            if dz.is_none() {
                by_barcode.push((ext.clone(), rg.clone(), false));
                continue;
            }
            time_left()?;
            match direct(dz.as_deref()) {
                Ok(Some(a)) => {
                    found += 1;
                    save(ctx, theme, ext, rg, Some(a), true)?;
                    done_count += 1;
                }
                Ok(None) => by_barcode.push((ext.clone(), rg.clone(), true)),
                Err(e) => report(&format!("BO {works} {ext} : {e}")),
            }
        }
        // 2. Les autres : codes-barres demandés à MusicBrainz par lots de 25
        // BO (une demande par lot au lieu d'une par BO), puis album Deezer
        // par code-barres.
        for chunk in by_barcode.chunks(BATCH) {
            time_left()?;
            let ids: Vec<&str> = chunk.iter().map(|(_, rg, _)| rg.as_str()).collect();
            let barcodes = match barcodes_of(&ids) {
                Ok(b) => b,
                Err(e) => {
                    // Lot illisible : redemandé au lancement suivant.
                    report(&format!("BO {works} (lot de {}) : {e}", ids.len()));
                    continue;
                }
            };
            for (ext, rg, had_deezer) in chunk {
                let list = barcodes.get(rg).cloned().unwrap_or_default();
                match by_barcodes(&list) {
                    Ok(a) => {
                        if a.is_some() {
                            found += 1;
                        }
                        save(ctx, theme, ext, rg, a, *had_deezer)?;
                        done_count += 1;
                    }
                    Err(e) => report(&format!("BO {works} {ext} : {e}")),
                }
                if done_count % 100 == 0 && done_count > 0 {
                    println!("  [BO {works}] {done_count} / {total} — {found} trouvées");
                }
            }
        }
        println!("  [BO {works}] {done_count} / {total} — {found} trouvées");
    }
    Ok(())
}

/// Erreur signalée (journal et journal des erreurs), sans arrêter l'étape.
fn report(e: &str) {
    println!("  ERREUR : {e}");
    crate::log(e);
}

/// Enregistre le résultat d'une œuvre (avec ou sans BO) : elle n'est plus
/// cherchée aux lancements suivants.
fn save(
    ctx: &mut Ctx,
    theme: &'static str,
    ext: &str,
    rg: &str,
    album: Option<(String, String, String)>,
    had_deezer: bool,
) -> Res {
    let items = match album {
        Some((deezer, title, barcode)) => vec![Item {
            theme,
            subset: "tous".to_owned(),
            id: ext.to_owned(),
            name: title,
            notoriety: 0,
            link: deezer,
            data: json!({ "musicbrainz": rg, "code_barres": barcode }).to_string(),
        }],
        None => Vec::new(),
    };
    ctx.db.save_step(&format!("bo:{theme}:{ext}"), &items)?;
    if had_deezer {
        ctx.db.mark(&format!("bo-deezer:{theme}:{ext}"))?;
    }
    Ok(())
}

/// Encode un texte pour une adresse web.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// BO par demande à MusicBrainz.
const BATCH: usize = 25;

/// Codes-barres des sorties de plusieurs groupes de sorties MusicBrainz, en
/// une recherche (pages de 100 sorties) : groupe → codes-barres.
fn barcodes_of(groups: &[&str]) -> Result<HashMap<String, Vec<String>>, String> {
    let query = format!("rgid:({})", groups.join(" OR "));
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let mut offset = 0u64;
    loop {
        let url = format!(
            "https://musicbrainz.org/ws/2/release?query={}&fmt=json&limit=100&offset={offset}",
            encode(&query)
        );
        let page = http::get_json(&url, &[])?;
        let releases = page["releases"].as_array().cloned().unwrap_or_default();
        for r in &releases {
            let (Some(group), Some(barcode)) =
                (r["release-group"]["id"].as_str(), r["barcode"].as_str())
            else {
                continue;
            };
            let barcode = barcode.trim();
            if !barcode.is_empty() && barcode.chars().all(|c| c.is_ascii_digit()) {
                let list = out.entry(group.to_owned()).or_default();
                if !list.iter().any(|b| b == barcode) {
                    list.push(barcode.to_owned());
                }
            }
        }
        offset += releases.len() as u64;
        let count = page["count"].as_u64().unwrap_or(0);
        if releases.is_empty() || offset >= count {
            return Ok(out);
        }
    }
}

/// Jeux de la base : nom court IGDB → identifiant IGDB.
fn slugs(ctx: &mut Ctx) -> Result<HashMap<String, String>, String> {
    let conn = ctx.db.conn();
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT id, json_extract(data, '$.slug') FROM items
             WHERE theme = 'jeux' AND json_extract(data, '$.slug') IS NOT NULL",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?)))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// L'album Deezer donné par Wikidata, s'il existe et a des extraits.
fn direct(deezer: Option<&str>) -> Result<Option<(String, String, String)>, String> {
    let Some(id) = deezer.filter(|d| d.chars().all(|c| c.is_ascii_digit())) else {
        return Ok(None);
    };
    let album = http::get_json(&format!("https://api.deezer.com/album/{id}"), &[])?;
    if !album["error"].is_null() {
        return Ok(None);
    }
    let playable = album["tracks"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|t| t["preview"].as_str().is_some_and(|p| !p.is_empty()));
    if !playable {
        return Ok(None);
    }
    let title = album["title"].as_str().unwrap_or_default().to_owned();
    let barcode = album["upc"].as_str().unwrap_or_default().to_owned();
    Ok(Some((id.to_owned(), title, barcode)))
}

/// L'album Deezer d'une BO d'après ses codes-barres : (numéro Deezer, titre,
/// code-barres), s'il a des extraits.
fn by_barcodes(barcodes: &[String]) -> Result<Option<(String, String, String)>, String> {
    for barcode in barcodes.iter().take(BARCODES) {
        let album = http::get_json(&format!("https://api.deezer.com/album/upc:{barcode}"), &[])?;
        if !album["error"].is_null() {
            continue;
        }
        let playable = album["tracks"]["data"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|t| t["preview"].as_str().is_some_and(|p| !p.is_empty()));
        if let (true, Some(id)) = (playable, album["id"].as_u64()) {
            let title = album["title"].as_str().unwrap_or_default().to_owned();
            return Ok(Some((id.to_string(), title, barcode.clone())));
        }
    }
    Ok(None)
}
