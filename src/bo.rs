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
        let mut found = 0usize;
        for (n, (ext, rg, dz)) in todo.iter().enumerate() {
            time_left()?;
            // Une BO illisible (album supprimé, réponse erronée…) : signalée,
            // redemandée au lancement suivant, sans arrêter les autres.
            let found_album = match direct(dz.as_deref()).and_then(|d| match d {
                Some(a) => Ok(Some(a)),
                None => album(rg),
            }) {
                Ok(a) => a,
                Err(e) => {
                    let e = format!("BO {works} {ext} : {e}");
                    println!("  ERREUR : {e}");
                    crate::log(&e);
                    continue;
                }
            };
            let items = match found_album {
                Some((deezer, title, barcode)) => {
                    found += 1;
                    vec![Item {
                        theme,
                        subset: "tous".to_owned(),
                        id: ext.clone(),
                        name: title,
                        notoriety: 0,
                        link: deezer,
                        data: json!({ "musicbrainz": rg, "code_barres": barcode }).to_string(),
                    }]
                }
                None => Vec::new(),
            };
            ctx.db.save_step(&format!("bo:{theme}:{ext}"), &items)?;
            if dz.is_some() {
                ctx.db.mark(&format!("bo-deezer:{theme}:{ext}"))?;
            }
            if (n + 1) % 100 == 0 {
                println!(
                    "  [BO {works}] {} / {} — {found} trouvées",
                    n + 1,
                    todo.len()
                );
            }
        }
    }
    Ok(())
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

/// L'album Deezer d'une BO (groupe de sorties MusicBrainz) : (numéro Deezer,
/// titre, code-barres), s'il a des extraits.
fn album(release_group: &str) -> Result<Option<(String, String, String)>, String> {
    let releases = http::get_json(
        &format!(
            "https://musicbrainz.org/ws/2/release?release-group={release_group}&fmt=json&limit=25"
        ),
        &[],
    )?;
    let mut barcodes: Vec<String> = releases["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["barcode"].as_str())
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_digit()))
        .collect();
    barcodes.dedup();
    for barcode in barcodes.into_iter().take(BARCODES) {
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
            return Ok(Some((id.to_string(), title, barcode)));
        }
    }
    Ok(None)
}
