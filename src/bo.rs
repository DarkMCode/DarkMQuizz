//! Bandes originales (paquet E du jeu) : pour chaque film, série ou jeu vidéo
//! assez connu de la base, l'album Deezer de sa BO, trouvé une fois pour
//! toutes ; le jeu n'a plus qu'à lire un extrait.
//!
//! Une seule méthode, Deezer, pour toutes les BO. Un album n'est retenu que
//! si toutes ces règles sont vraies :
//! 1. il est classé dans le genre « Films/Jeux vidéo » de Deezer ;
//! 2. son titre, sans les mentions habituelles (« Original Motion Picture
//!    Soundtrack », « Bande originale du film »…), est exactement le titre
//!    original de l'œuvre ;
//! 3. il est sorti la même année que l'œuvre, à un an près ;
//! 4. il a au moins un extrait ;
//! 5. il n'y a qu'un candidat (les éditions d'un même album par le même
//!    artiste comptent pour un : la plus ancienne est gardée), et aucune autre
//!    œuvre de la base n'a ce titre et cette année.
//!
//! Thèmes `bo_films`, `bo_series`, `bo_jeux` : identifiant = celui de
//! l'œuvre, lien = numéro de l'album Deezer. Chaque œuvre est cherchée une
//! seule fois (étape `bo:<thème>:<id>`) : seules les nouvelles le sont aux
//! lancements suivants.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{db::Item, http, time_left, Ctx, Res};

const API: &str = "https://api.deezer.com";

/// (thème des œuvres, thème des BO).
const KINDS: &[(&str, &str)] = &[
    ("films", "bo_films"),
    ("series", "bo_series"),
    ("jeux", "bo_jeux"),
];

/// Œuvres cherchées : celles que le jeu peut poser, c'est-à-dire au-dessus
/// du plancher de notoriété du jeu (la plus connue ÷ 1000).
const PLANCHER: f64 = 1000.0;

/// Étape marquée quand les BO de l'ancienne méthode ont été effacées.
const METHOD_STEP: &str = "bo:methode-deezer";

/// Mots qui signalent une mention de BO dans un titre d'album.
const MARKERS: &[&str] = &[
    "soundtrack",
    "score",
    "ost",
    "o s t",
    "motion picture",
    "music from",
    "music inspired",
    "songs from",
    "inspired by",
    "original",
    "bande originale",
    "b o",
    "musique du film",
    "musique originale",
    "the film",
    "film",
    "movie",
    "series",
    "serie",
    "game",
    "video game",
    "jeu video",
];

pub fn check() -> Result<(), String> {
    films_genre().map(|_| ())
}

/// Une œuvre à chercher.
struct Work {
    id: String,
    title: String,
    year: i32,
}

pub fn build(ctx: &mut Ctx) -> Res {
    // Une seule fois : les BO trouvées par l'ancienne méthode sont effacées,
    // pour que toutes viennent de la même.
    if !ctx.db.done(METHOD_STEP)? {
        for (_, theme) in KINDS {
            ctx.db
                .conn()
                .execute("DELETE FROM items WHERE theme = ?1", [theme])
                .map_err(|e| e.to_string())?;
        }
        ctx.db.forget("bo:")?;
        ctx.db.forget("bo-deezer:")?;
        ctx.db.mark(METHOD_STEP)?;
        println!("BO : anciennes BO effacées ; une seule méthode désormais (Deezer).");
    }
    let genre = films_genre()?;
    for (works, theme) in KINDS {
        let (all, twins) = works_of(ctx, works)?;
        let todo: Vec<&Work> = all
            .iter()
            .filter(|w| !ctx.db.done(&step(theme, &w.id)).unwrap_or(false))
            .collect();
        println!("BO ({works}) : {} à chercher", todo.len());
        let total = todo.len();
        let (mut done, mut found) = (0usize, 0usize);
        for work in todo {
            time_left()?;
            let key = (normalize(&work.title), work.year);
            let result = if twins.get(&key).copied().unwrap_or(0) > 1 {
                Ok(None)
            } else {
                search(genre, work)
            };
            match result {
                Ok(album) => {
                    if album.is_some() {
                        found += 1;
                    }
                    save(ctx, theme, work, album)?;
                    done += 1;
                }
                // Œuvre non marquée : cherchée de nouveau au lancement suivant.
                Err(e) => report(&format!("BO {works} {} : {e}", work.id)),
            }
            if done % 500 == 0 && done > 0 {
                println!("  [BO {works}] {done} / {total} — {found} trouvées");
            }
        }
        println!("  [BO {works}] {done} / {total} — {found} trouvées");
    }
    Ok(())
}

fn step(theme: &str, id: &str) -> String {
    format!("bo:{theme}:{id}")
}

/// Erreur signalée (journal et journal des erreurs), sans arrêter l'étape.
fn report(e: &str) {
    println!("  ERREUR : {e}");
    crate::log(e);
}

/// Les œuvres à chercher (au-dessus du plancher, les plus connues d'abord),
/// et le nombre d'œuvres de la base par (titre, année) : un titre partagé
/// n'est pas cherché.
#[allow(clippy::type_complexity)]
fn works_of(
    ctx: &mut Ctx,
    works: &str,
) -> Result<(Vec<Work>, HashMap<(String, i32), u32>), String> {
    let conn = ctx.db.conn();
    let mut stmt = conn
        .prepare(
            "SELECT id, MAX(name), MAX(notoriety), MAX(data) FROM items
             WHERE theme = ?1 GROUP BY id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([works], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    let mut max = 0i64;
    for row in rows {
        let (id, name, notoriety, data) = row.map_err(|e| e.to_string())?;
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let title = data["original"]
            .as_str()
            .filter(|t| !t.is_empty())
            .unwrap_or(&name)
            .to_owned();
        let year = data["date"]
            .as_str()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse().ok())
            .or_else(|| data["annee"].as_i64().map(|y| y as i32));
        let Some(year) = year else {
            continue;
        };
        max = max.max(notoriety);
        all.push((Work { id, title, year }, notoriety));
    }
    let mut twins: HashMap<(String, i32), u32> = HashMap::new();
    for (w, _) in &all {
        *twins.entry((normalize(&w.title), w.year)).or_default() += 1;
    }
    let floor = (max as f64 / PLANCHER).max(1.0);
    let mut kept: Vec<(Work, i64)> = all
        .into_iter()
        .filter(|(_, n)| *n as f64 >= floor)
        .collect();
    kept.sort_by(|a, b| b.1.cmp(&a.1));
    Ok((kept.into_iter().map(|(w, _)| w).collect(), twins))
}

/// Demande à Deezer ; « trop de demandes » (code 4 dans la réponse) :
/// nouvel essai après une pause (3 au plus).
fn deezer(url: &str) -> Result<Value, String> {
    let mut last = String::new();
    for attempt in 1..=3u64 {
        let json = http::get_json(url, &[])?;
        let error = json.as_object().and_then(|o| o.get("error")).cloned();
        match error {
            None => return Ok(json),
            Some(error) if error["code"].as_i64() == Some(4) => {
                last = format!("Deezer : {error}");
                std::thread::sleep(Duration::from_secs(5 * attempt));
            }
            Some(error) => return Err(format!("Deezer : {error}")),
        }
    }
    Err(last)
}

/// Numéro du genre « Films/Jeux vidéo » de Deezer.
fn films_genre() -> Result<i64, String> {
    let genres = deezer(&format!("{API}/genre"))?;
    let list = genres["data"]
        .as_array()
        .ok_or("Deezer : liste des genres absente")?;
    let found: Vec<&Value> = list
        .iter()
        .filter(|g| normalize(g["name"].as_str().unwrap_or_default()).contains("film"))
        .collect();
    match found.as_slice() {
        [one] => one["id"]
            .as_i64()
            .ok_or_else(|| "Deezer : numéro du genre Films absent".to_owned()),
        _ => Err(format!(
            "Deezer : genre « Films » introuvable ou ambigu : {}",
            list.iter()
                .map(|g| format!("{} {}", g["id"], g["name"]))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Une BO retenue : (numéro Deezer, titre, artiste, date).
type Album = (i64, String, String, String);

/// La BO d'une œuvre selon les règles du module, ou `None`.
fn search(genre: i64, work: &Work) -> Result<Option<Album>, String> {
    let wanted = normalize(&work.title);
    if wanted.is_empty() {
        return Ok(None);
    }
    let query = encode(&format!("album:\"{}\"", work.title));
    let found = deezer(&format!("{API}/search/album?q={query}&limit=100"))?;
    let albums = found["data"].as_array().cloned().unwrap_or_default();
    let mut kept: Vec<Album> = Vec::new();
    for album in albums
        .iter()
        .filter(|a| normalize(&strip_markers(a["title"].as_str().unwrap_or_default())) == wanted)
    {
        let Some(id) = album["id"].as_i64() else {
            continue;
        };
        let detail = deezer(&format!("{API}/album/{id}"))?;
        let date = detail["release_date"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let year: i32 = date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
        let in_genre = detail["genre_id"].as_i64() == Some(genre)
            || detail["genres"]["data"]
                .as_array()
                .is_some_and(|g| g.iter().any(|g| g["id"].as_i64() == Some(genre)));
        let playable = detail["tracks"]["data"].as_array().is_some_and(|t| {
            t.iter()
                .any(|t| !t["preview"].as_str().unwrap_or_default().is_empty())
        });
        if in_genre && playable && (year - work.year).abs() <= 1 {
            kept.push((
                id,
                detail["title"].as_str().unwrap_or_default().to_owned(),
                detail["artist"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                date,
            ));
        }
    }
    let Some(first) = kept.first() else {
        return Ok(None);
    };
    // Candidats d'artistes différents : on ne choisit pas.
    let artist = normalize(&first.2);
    if kept.iter().any(|a| normalize(&a.2) != artist) {
        return Ok(None);
    }
    // Éditions d'un même album : la plus ancienne.
    kept.sort_by(|a, b| a.3.cmp(&b.3));
    Ok(kept.into_iter().next())
}

/// Enregistre le résultat d'une œuvre (avec ou sans BO) : elle n'est plus
/// cherchée aux lancements suivants.
fn save(ctx: &mut Ctx, theme: &'static str, work: &Work, album: Option<Album>) -> Res {
    let items = match album {
        Some((deezer, title, artist, date)) => vec![Item {
            theme,
            subset: "tous".to_owned(),
            id: work.id.clone(),
            name: title,
            notoriety: 0,
            link: deezer.to_string(),
            data: json!({ "artiste": artist, "date": date }).to_string(),
        }],
        None => Vec::new(),
    };
    ctx.db.save_step(&step(theme, &work.id), &items)?;
    Ok(())
}

/// Encode un texte pour une adresse.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Minuscules, sans accents ni ponctuation, espaces simples.
fn normalize(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        let c = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            '&' => {
                out.push_str(" and ");
                continue;
            }
            c => c,
        };
        out.push(if c.is_alphanumeric() { c } else { ' ' });
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Le texte contient-il une mention de BO ?
fn has_marker(text: &str) -> bool {
    let t = format!(" {} ", normalize(text));
    MARKERS.iter().any(|m| t.contains(&format!(" {m} ")))
}

/// Titre d'album sans ses mentions de BO : parties entre parenthèses ou
/// crochets qui en contiennent, et fin après « - » ou « : » qui en contient.
fn strip_markers(title: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut group = String::new();
    for c in title.chars() {
        match c {
            '(' | '[' => {
                if depth == 0 {
                    group.clear();
                } else {
                    group.push(c);
                }
                depth += 1;
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if !has_marker(&group) {
                        out.push('(');
                        out.push_str(&group);
                        out.push(')');
                    }
                } else {
                    group.push(c);
                }
            }
            _ if depth > 0 => group.push(c),
            _ => out.push(c),
        }
    }
    for sep in [" - ", ": ", " – "] {
        if let Some(pos) = out.find(sep) {
            if has_marker(&out[pos + sep.len()..]) {
                out.truncate(pos);
            }
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_retirees() {
        for (album, title) in [
            ("Inception (Music from the Motion Picture)", "inception"),
            (
                "Interstellar [Original Motion Picture Soundtrack]",
                "interstellar",
            ),
            ("Drive - Original Motion Picture Soundtrack", "drive"),
            ("Amélie (Bande originale du film)", "amelie"),
            (
                "Stranger Things (Music from the Netflix Original Series)",
                "stranger things",
            ),
            ("The Last of Us (Video Game Soundtrack)", "the last of us"),
            ("Up (Live)", "up live"),
        ] {
            assert_eq!(normalize(&strip_markers(album)), title, "{album}");
        }
    }

    #[test]
    fn adresse_encodee() {
        assert_eq!(encode("album:\"Up\""), "album%3A%22Up%22");
    }
}
