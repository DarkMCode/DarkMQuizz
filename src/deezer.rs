//! Musique (Deezer) : **tous** les artistes connus de Wikidata qui ont une
//! page Deezer, avec leurs fans (la notoriété), et tous leurs albums, avec
//! leurs fans. Style ▶ sous-style : les genres Wikidata de l'artiste (le
//! sous-style) et les grands styles dont ils font partie.
//!
//! Sous-ensembles : `artistes` par style et sous-style ; `albums` par style,
//! sous-style et décennie. Revu tous les trois mois (les fans changent).

use std::collections::{HashMap, HashSet};

use rusqlite::params;
use serde_json::{json, Value};

use crate::{
    db::Item,
    http, time_left,
    wd::{self, Field, Kind},
    Ctx, Res,
};

const API: &str = "https://api.deezer.com";

/// Grands styles dont l'identifiant Wikidata est fixé (leur nom anglais
/// Wikidata n'est pas celui de la liste : « hip-hop »…). Identifiants
/// vérifiés (fiches MusicBrainz des genres).
// Numéros Wikidata de tous les styles, fixés : les chercher par leur nom
// anglais à chaque lancement bloquait la musique (demandes trop longues pour
// le serveur). Ceux de la base publiée ont été vérifiés.
const STYLE_IDS: &[(&str, u32)] = &[
    ("rock music", 11399),
    ("pop music", 37073),
    ("hip hop music", 11401),
    ("electronic music", 9778),
    ("jazz", 8341),
    ("classical music", 9730),
    ("heavy metal", 38848),
    ("reggae", 9794),
    ("soul music", 131272),
    ("country music", 83440),
    ("blues", 9759),
    ("punk rock", 3071),
    ("folk music", 43343),
    ("rhythm and blues", 45981),
    ("funk", 164444),
    ("disco", 58339),
    ("chanson", 1062400),
    ("world music", 205049),
    ("Latin music", 18345375),
    ("gospel music", 180268),
];

/// Grands styles (noms anglais Wikidata) ; leurs sous-genres comptent aussi.
const STYLES: &[&str] = &[
    "rock music",
    "pop music",
    "hip hop music",
    "electronic music",
    "jazz",
    "classical music",
    "heavy metal",
    "reggae",
    "soul music",
    "country music",
    "blues",
    "punk rock",
    "folk music",
    "rhythm and blues",
    "funk",
    "disco",
    "chanson",
    "world music",
    "Latin music",
    "gospel music",
];

pub fn check() -> Result<(), String> {
    let json = http::get_json(&format!("{API}/genre"), &[])?;
    if json["data"].as_array().is_some_and(|d| !d.is_empty()) {
        Ok(())
    } else {
        Err("Deezer : réponse inattendue".into())
    }
}

/// Une demande Deezer : `None` si l'élément n'existe plus. Deezer signale
/// ses limites dans la réponse (code 4 ou 700) : sa limite se libère au
/// bout de 5 secondes, donc on attend 5 secondes et on recommence. Les
/// attentes sont comptées et écrites dans le journal (au plus une ligne
/// par minute), pour qu'un ralentissement se voie toujours.
fn get(url: &str) -> Result<Option<serde_json::Value>, String> {
    const TRIES: u32 = 12;
    const PAUSE: std::time::Duration = std::time::Duration::from_secs(5);
    for _ in 0..TRIES {
        let Some(json) = http::get_json_opt(url, &[])? else {
            return Ok(None);
        };
        match json["error"]["code"].as_u64() {
            None => return Ok(Some(json)),
            Some(800) => return Ok(None),
            Some(4) | Some(700) => {
                slowed();
                std::thread::sleep(PAUSE);
            }
            Some(code) => {
                return Err(format!(
                    "Deezer : erreur {code} {} ({url})",
                    json["error"]["message"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    Err(format!(
        "Deezer : limite toujours atteinte après {TRIES} attentes de 5 s ({url})"
    ))
}

/// Compte une attente imposée par Deezer ; l'écrit au plus une fois par
/// minute.
fn slowed() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static STATE: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (since, count) = state.get_or_insert((Instant::now(), 0));
    *count += 1;
    if since.elapsed() >= Duration::from_secs(60) {
        println!("  [musique] Deezer freine : {count} attentes de 5 s depuis une minute");
        *state = Some((Instant::now(), 0));
    }
}

/// Identifiant MusicBrainz de chaque artiste (Wikidata), ajouté à sa fiche
/// une fois par cycle : fanart.tv le demande pour les logos de groupes.
/// Les fiches sont marquées comme modifiées pour être publiées (la première
/// version de cette étape ne le faisait pas : d'où le nouveau nom d'étape).
fn musicbrainz_once(ctx: &mut Ctx, key: &str) -> Res {
    let step = format!("{key}:musicbrainz-publie");
    if ctx.db.done(&step)? {
        return Ok(());
    }
    // Artistes Deezer de Wikidata qui ont un identifiant MusicBrainz.
    let mut by_qid: HashMap<u32, String> = HashMap::new();
    for digit in 1..=9 {
        let rows = wd::query_all(
            &format!(
                "SELECT ?q ?m WHERE {{ ?q wdt:P2722 ?d ; wdt:P434 ?m . \
                 FILTER(STRSTARTS(?d, \"{digit}\")) }}"
            ),
            "MusicBrainz des artistes Deezer",
        )?;
        for r in rows {
            if let (Some(q), Some(m)) = (r.get("q").and_then(|v| wd::qid(v)), r.get("m")) {
                by_qid.entry(q).or_insert_with(|| m.to_string());
            }
        }
    }
    let err = |e: rusqlite::Error| e.to_string();
    let stamp = ctx.db.stamp();
    let conn = ctx.db.conn();
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare("SELECT rowid, data FROM items WHERE theme = 'artistes'")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)?
    };
    let tx = conn.transaction().map_err(err)?;
    let mut count = 0usize;
    for (rowid, data) in rows {
        let mut value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let Some(qid) = value["wikidata"]
            .as_str()
            .and_then(|q| q.strip_prefix('Q'))
            .and_then(|q| q.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(mbid) = by_qid.get(&qid) else {
            continue;
        };
        let Some(fields) = value.as_object_mut() else {
            continue;
        };
        fields.insert("musicbrainz".to_owned(), json!(mbid));
        tx.execute(
            "UPDATE items SET data = ?1, modifie = ?3 WHERE rowid = ?2",
            params![value.to_string(), rowid, stamp],
        )
        .map_err(err)?;
        count += 1;
    }
    tx.commit().map_err(err)?;
    println!(
        "Identifiants MusicBrainz : {count} fiches d'artistes complétées ({} artistes dans Wikidata).",
        by_qid.len()
    );
    ctx.db.mark(&step)?;
    Ok(())
}

/// Cycle de trois mois (ex. « 2026-T4 »).
fn cycle(ctx: &Ctx) -> String {
    format!("{}-T{}", ctx.year, (ctx.month - 1) / 3 + 1)
}

/// Liste des artistes : (n° Deezer, « Q-id|genre|genre… »).
fn artists() -> Res<Vec<(u32, String)>> {
    let mut by_artist: HashMap<u32, u32> = HashMap::new();
    for digit in 1..=9 {
        let rows = wd::query_all(
            &format!(
                "SELECT ?q ?d WHERE {{ ?q wdt:P2722 ?d . FILTER(STRSTARTS(?d, \"{digit}\")) }}"
            ),
            "artistes Deezer",
        )?;
        for r in rows {
            if let (Some(q), Some(d)) = (
                r.get("q").and_then(|v| wd::qid(v)),
                r.get("d").and_then(|v| v.parse::<u32>().ok()),
            ) {
                by_artist.insert(d, q);
            }
        }
    }
    println!("Artistes Deezer dans Wikidata : {}", by_artist.len());
    let mut qids: Vec<u32> = by_artist.values().copied().collect();
    qids.sort_unstable();
    qids.dedup();
    let field = [Field {
        name: "g",
        path: "wdt:P136",
        kind: Kind::All,
    }];
    let mut genres: HashMap<u32, Vec<u32>> = HashMap::new();
    for chunk in qids.chunks(2000) {
        time_left()?;
        for r in wd::fetch(chunk, &field)? {
            genres.insert(r.qid, r.qids("g"));
        }
    }
    let mut out: Vec<(u32, String)> = by_artist
        .into_iter()
        .map(|(d, q)| {
            let mut info = format!("Q{q}");
            for g in genres.get(&q).into_iter().flatten() {
                info.push_str(&format!("|{g}"));
            }
            (d, info)
        })
        .collect();
    out.sort_unstable();
    Ok(out)
}

/// Style ▶ sous-style d'un artiste : toutes les paires.
fn subsets(genres: &[u32], styles: &[(u32, HashSet<u32>)]) -> Vec<String> {
    let mut out = Vec::new();
    for g in genres {
        let mut matched = false;
        for (s, set) in styles {
            if set.contains(g) {
                out.push(format!("style=Q{s};sous-style=Q{g}"));
                matched = true;
            }
        }
        if !matched {
            out.push(format!("style=autre;sous-style=Q{g}"));
        }
    }
    if out.is_empty() {
        out.push("style=autre;sous-style=aucun".to_owned());
    }
    out.sort();
    out.dedup();
    out
}

fn artist_items(
    deezer_id: u32,
    info: &str,
    styles: &[(u32, HashSet<u32>)],
) -> Result<Vec<Item>, String> {
    let Some(artist) = get(&format!("{API}/artist/{deezer_id}"))? else {
        return Ok(Vec::new());
    };
    let Some(name) = artist["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    else {
        return Ok(Vec::new());
    };
    let mut parts = info.split('|');
    let qid = parts.next().unwrap_or_default().to_owned();
    let genres: Vec<u32> = parts.filter_map(|g| g.parse().ok()).collect();
    let sets = subsets(&genres, styles);
    let fans = artist["nb_fan"].as_u64().unwrap_or(0);
    let mut out = Vec::new();
    let data = json!({ "wikidata": qid, "albums": artist["nb_album"] }).to_string();
    for s in &sets {
        out.push(Item {
            theme: "artistes",
            subset: s.clone(),
            id: deezer_id.to_string(),
            name: name.to_owned(),
            notoriety: fans,
            link: artist["picture_xl"].as_str().unwrap_or_default().to_owned(),
            data: data.clone(),
        });
    }
    // Tous ses albums.
    let mut index = 0;
    while let Some(page) = get(&format!(
        "{API}/artist/{deezer_id}/albums?limit=100&index={index}"
    ))? {
        let list = page["data"].as_array().cloned().unwrap_or_default();
        for album in &list {
            let (Some(id), Some(title)) = (album["id"].as_u64(), album["title"].as_str()) else {
                continue;
            };
            let date = album["release_date"].as_str().unwrap_or_default();
            let decade = date
                .get(..4)
                .and_then(|y| y.parse::<u32>().ok())
                .map(|y| (y / 10 * 10).to_string())
                .unwrap_or_else(|| "inconnue".to_owned());
            let data = json!({
                "artiste": deezer_id,
                "date": date,
                "type": album["record_type"].as_str(),
            })
            .to_string();
            for s in &sets {
                out.push(Item {
                    theme: "albums",
                    subset: format!("{s};decennie={decade}"),
                    id: id.to_string(),
                    name: title.trim().to_owned(),
                    notoriety: album["fans"].as_u64().unwrap_or(0),
                    // Identifiant de la pochette (le jeu refait l'adresse).
                    link: album["md5_image"]
                        .as_str()
                        .or_else(|| album["cover_xl"].as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    data: data.clone(),
                });
            }
        }
        if list.len() < 100 || page["next"].is_null() {
            break;
        }
        index += 100;
    }
    Ok(out)
}

pub fn build(ctx: &mut Ctx) -> Res {
    let cycle = cycle(ctx);
    let key = format!("deezer:{cycle}");
    if ctx.db.done(&format!("{key}:fini"))? {
        musicbrainz_once(ctx, &key)?;
        println!("Déjà à jour pour ce trimestre.");
        return Ok(());
    }
    if !ctx.db.done(&format!("{key}:liste"))? {
        let list = artists()?;
        ctx.db.add_pending_info(&key, &list)?;
        ctx.db.mark(&format!("{key}:liste"))?;
    }
    // Les grands styles et leurs sous-genres.
    let by_name: Vec<&str> = STYLES
        .iter()
        .copied()
        .filter(|s| !STYLE_IDS.iter().any(|(n, _)| n == s))
        .collect();
    let mut names = if by_name.is_empty() {
        HashMap::new()
    } else {
        wd::by_english_name(&by_name, "")?
    };
    for (name, q) in STYLE_IDS {
        names.insert((*name).to_owned(), *q);
    }
    // Sous-genres de chaque style : gardés avec les classes des thèmes
    // (`travail/classes.json`), demandés à Wikidata une seule fois.
    println!("Styles et sous-genres…");
    let mut cache = crate::wikidata::ClassCache::load();
    let mut styles = Vec::new();
    let mut style_names = Vec::new();
    for s in STYLES {
        let q = names[*s];
        styles.push((q, cache.closure(q)?));
        style_names.push(q);
    }
    let labels = wd::labels(&style_names)?;
    ctx.db.save_names(
        &labels
            .into_iter()
            .map(|(q, n)| (format!("Q{q}"), n))
            .collect::<Vec<_>>(),
    )?;
    let mut known: HashSet<String> = ctx.db.all_names()?.into_keys().collect();
    let total = ctx.db.count_candidates(&key, false)?;
    let mut done = 0u64;
    loop {
        time_left()?;
        let batch = ctx.db.pending_info(&key, 20)?;
        if batch.is_empty() {
            break;
        }
        let mut items = Vec::new();
        let mut genres = Vec::new();
        for (id, info) in &batch {
            items.extend(artist_items(*id, info, &styles)?);
            genres.extend(
                info.split('|')
                    .skip(1)
                    .filter_map(|g| g.parse::<u32>().ok()),
            );
        }
        // Noms des sous-styles, pour le jeu.
        let missing: Vec<u32> = genres
            .into_iter()
            .filter(|g| !known.contains(&format!("Q{g}")))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if !missing.is_empty() {
            let found: Vec<(String, String)> = wd::labels(&missing)?
                .into_iter()
                .map(|(q, n)| (format!("Q{q}"), n))
                .collect();
            ctx.db.save_names(&found)?;
            // Même sans nom trouvé, inutile de redemander.
            known.extend(missing.iter().map(|g| format!("Q{g}")));
        }
        let ids: Vec<u32> = batch.iter().map(|(id, _)| *id).collect();
        ctx.db.save_candidates(&key, &ids, &items)?;
        done += ids.len() as u64;
        if done % 1000 < 20 {
            let pending = ctx.db.count_candidates(&key, true)?;
            println!(
                "  [musique] {} / {total} artistes — {} artistes, {} albums",
                total.saturating_sub(pending),
                ctx.db.count("artistes")?,
                ctx.db.count("albums")?
            );
        }
    }
    ctx.db.mark(&format!("{key}:fini"))?;
    musicbrainz_once(ctx, &key)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_et_sous_styles() {
        let styles = vec![(1, HashSet::from([1, 10, 11])), (2, HashSet::from([2, 11]))];
        assert_eq!(
            subsets(&[11], &styles),
            vec!["style=Q1;sous-style=Q11", "style=Q2;sous-style=Q11"]
        );
        assert_eq!(subsets(&[99], &styles), vec!["style=autre;sous-style=Q99"]);
        assert_eq!(subsets(&[], &styles), vec!["style=autre;sous-style=aucun"]);
    }
}
