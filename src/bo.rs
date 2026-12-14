//! Bandes originales (paquet E du jeu) : pour chaque film, série ou jeu vidéo
//! assez connu de la base, l'album Deezer de sa BO, trouvé une fois pour
//! toutes ; le jeu n'a plus qu'à lire un extrait.
//!
//! Une seule méthode, Deezer, pour toutes les BO. Recherche par le titre
//! original, puis, s'il ne donne rien, par le titre français et le titre
//! américain ou anglais (TMDB) de l'œuvre (année exigée à un an près) ; chaque titre est cherché seul puis avec le compositeur (TMDB pour les films et les
//! séries, Wikidata pour les jeux). Un album n'est retenu que si toutes ces
//! règles sont vraies :
//! 1. il est signé du compositeur de l'œuvre, ou classé dans le genre
//!    « Films/Jeux vidéo » de Deezer, ou son titre se déclare lui-même BO
//!    (« Original Motion Picture Soundtrack », « Bande originale du film »…) :
//!    Deezer range des BO dans tous les genres ;
//! 2. son titre, sans les mentions habituelles (BO, éditions), est exactement
//!    le titre original de l'œuvre ;
//! 3. il n'est pas sorti avant l'œuvre (à un an près) ; si plusieurs œuvres de
//!    la base ont ce titre (remakes…), il est sorti la même année qu'elle, à
//!    un an près (les BO sont souvent rééditées : date de Deezer plus tardive) ;
//! 4. il a au moins un extrait.
//! Les candidats sont vérifiés du plus probable au moins probable (signé du
//! compositeur, puis genre Films avec mention de BO…) ; le premier qui passe est gardé : toutes
//! les éditions et versions (compositeur, chansons) sont des BO de l'œuvre.
//! Plusieurs œuvres sont cherchées à la fois, sous la limite de Deezer.
//!
//! Thèmes `bo_films`, `bo_series`, `bo_jeux` : identifiant = celui de
//! l'œuvre, lien = numéro de l'album Deezer. Chaque œuvre est cherchée une
//! seule fois (étape `bo:<thème>:<id>`) : seules les nouvelles le sont aux
//! lancements suivants.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{db::Item, http, time_left, wd, Ctx, Res};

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
/// Étape marquée quand les œuvres restées sans BO avec les premières règles
/// (recherche « album: » de Deezer, refus quand plusieurs artistes, BO
/// rangées par Deezer hors du genre Films, compositeur, autres titres) ont
/// été remises à chercher.
const RULES_STEP: &str = "bo:regles-8";

/// Autres titres essayés au plus par œuvre (quand le titre original ne
/// donne rien) : le titre français, puis l'américain ou l'anglais.
const OTHER_TITLES: usize = 2;

/// Œuvres cherchées en même temps (les demandes restent sous la limite de
/// Deezer, réglée dans `http`).
const WORKERS: usize = 6;

/// Mots par lesquels un album se déclare lui-même BO.
const SOUNDTRACK_WORDS: &[&str] = &[
    "soundtrack",
    "motion picture",
    "original score",
    "music from",
    "songs from",
    "ost",
    "o s t",
    "bande originale",
    "b o",
    "musique du film",
    "musique originale",
];

/// Mots qui signalent une mention de BO ou d'édition dans un titre d'album
/// (retirés avant de comparer au titre de l'œuvre).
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
    // Éditions d'un même album.
    "edition",
    "deluxe",
    "expanded",
    "remastered",
    "remaster",
    "anniversary",
    "complete",
];

pub fn check() -> Result<(), String> {
    films_genre().map(|_| ())
}

/// Une œuvre à chercher.
struct Work {
    id: String,
    title: String,
    year: i32,
    /// Jeux : identifiant IGDB textuel (« grand-theft-auto-v »), relié au
    /// compositeur par Wikidata.
    slug: String,
    /// Autres titres connus dans la base (titre français, autres noms IGDB).
    others: Vec<String>,
    /// Jeux : le jeu d'origine, si celui-ci en est un portage ou une version
    /// (même jeu, même musique), selon IGDB.
    origin: Option<String>,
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
    // Une seule fois : les œuvres restées sans BO avec les premières règles
    // sont cherchées de nouveau (celles qui en ont une la gardent).
    if !ctx.db.done(RULES_STEP)? {
        for (_, theme) in KINDS {
            let prefix = format!("bo:{theme}:");
            ctx.db
                .conn()
                .execute(
                    "DELETE FROM progress
                     WHERE substr(step, 1, length(?1)) = ?1
                       AND substr(step, length(?1) + 1) NOT IN
                           (SELECT id FROM items WHERE theme = ?2)",
                    [prefix.as_str(), theme],
                )
                .map_err(|e| e.to_string())?;
        }
        ctx.db.mark(RULES_STEP)?;
        println!("BO : œuvres sans BO remises à chercher (recherche Deezer corrigée).");
    }
    let genre = films_genre()?;
    println!(
        "BO : une demande à Deezer toutes les {:.2} s (limite publiée de Deezer).",
        http::current_interval("api.deezer.com").as_secs_f64()
    );
    // Titres de toutes les œuvres de la base (films, séries, jeux) : un album
    // n'est pas pris si le titre cherché y fait partie du titre d'une autre
    // œuvre (« The Dark Knight » pour « Dark »).
    let mut lists = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    for (works, theme) in KINDS {
        let (all, titles, main) = works_of(ctx, works)?;
        known.extend(titles.keys().cloned());
        lists.push((*works, *theme, all, titles, main));
    }
    for (works, theme, all, titles, main) in &lists {
        // Jeux : les portages doivent être connus avant de chercher.
        if *works == "jeux" && !ctx.db.done(crate::igdb::PORTS_STEP)? {
            println!("BO (jeux) : en attente de la relecture des jeux d'IGDB (portages).");
            continue;
        }
        let todo: Vec<&Work> = all
            .iter()
            .filter(|w| !ctx.db.done(&step(theme, &w.id)).unwrap_or(false))
            .collect();
        println!("BO ({works}) : {} à chercher", todo.len());
        let games = if *works == "jeux" && !todo.is_empty() {
            game_composers()?
        } else {
            HashMap::new()
        };
        let lists = Lists {
            titles,
            main,
            known: &known,
        };
        search_all(ctx, genre, works, theme, &todo, &lists, &games)?;
        if *works == "jeux" {
            copy_ports(ctx, theme, all)?;
        }
    }
    Ok(())
}

/// Cherche les BO de `todo` avec plusieurs œuvres à la fois ; les résultats
/// sont enregistrés ici, un par un, dans l'ordre où ils arrivent.
fn search_all(
    ctx: &mut Ctx,
    genre: i64,
    works: &str,
    theme: &'static str,
    todo: &[&Work],
    lists: &Lists,
    games: &HashMap<String, Vec<String>>,
) -> Res {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    let total = todo.len();
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let mut stats = Stats::default();
    let mut done = 0usize;
    let mut outcome: Res = Ok(());
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for _ in 0..WORKERS {
            let send = send.clone();
            let (next, stop) = (&next, &stop);
            scope.spawn(move || loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(work) = todo.get(i) else {
                    break;
                };
                let result = composers(works, work, games)
                    .and_then(|names| search_all_titles(genre, works, work, &names, lists));
                if send.send((*work, result)).is_err() {
                    break;
                }
            });
        }
        drop(send);
        for (work, result) in receive {
            if outcome.is_err() {
                continue;
            }
            if let Err(e) = time_left() {
                stop.store(true, Ordering::Relaxed);
                outcome = Err(e);
                continue;
            }
            match result {
                Ok((album, counts)) => {
                    stats.add(&counts);
                    if let Err(e) = save(ctx, theme, work, album) {
                        stop.store(true, Ordering::Relaxed);
                        outcome = Err(e);
                        continue;
                    }
                    done += 1;
                }
                // Œuvre non marquée : cherchée de nouveau au lancement suivant.
                Err(e) => report(&format!("BO {works} {} : {e}", work.id)),
            }
            if done % 500 == 0 && done > 0 {
                println!("  [BO {works}] {done} / {total} — {}", stats.line());
            }
        }
    });
    println!("  [BO {works}] {done} / {total} — {}", stats.line());
    outcome
}

/// Comptes d'une recherche : trouvées, et pourquoi les autres ne l'ont pas
/// été (œuvres), et pourquoi des albums au bon titre ont été refusés.
#[derive(Default)]
struct Stats {
    found: usize,
    /// Dont trouvées grâce au compositeur.
    by_composer: usize,
    /// Dont trouvées grâce à un autre titre que le titre original.
    by_other_title: usize,
    /// Dont trouvées par un nom d'album qui contient le titre.
    by_contains: usize,
    /// Œuvres : aucun album à ce titre.
    no_title: usize,
    /// Œuvres : albums au bon titre, tous refusés.
    refused: usize,
    /// Albums refusés : autre genre sans mention de BO, année, sans extrait.
    genre: usize,
    year: usize,
    preview: usize,
}

impl Stats {
    fn add(&mut self, o: &Stats) {
        self.found += o.found;
        self.by_composer += o.by_composer;
        self.by_other_title += o.by_other_title;
        self.by_contains += o.by_contains;
        self.no_title += o.no_title;
        self.refused += o.refused;
        self.genre += o.genre;
        self.year += o.year;
        self.preview += o.preview;
    }

    fn line(&self) -> String {
        format!(
            "{} trouvées (dont {} par le compositeur, {} par un autre titre, {} par un nom qui contient le titre) — sans BO : aucun album à ce titre {}, albums refusés {} — albums refusés : \
             genre (sans mention de BO) {}, année {}, sans extrait {}",
            self.found,
            self.by_composer,
            self.by_other_title,
            self.by_contains,
            self.no_title,
            self.refused,
            self.genre,
            self.year,
            self.preview
        )
    }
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
/// et le nombre d'œuvres de la base par titre (remakes…).
#[allow(clippy::type_complexity)]
/// Titres d'un genre d'œuvres et de toute la base, pour la recherche.
struct Lists<'a> {
    /// Nombre d'œuvres de ce genre par titre normalisé.
    titles: &'a HashMap<String, u32>,
    /// Le même, sans les portages et versions d'un autre jeu.
    main: &'a HashMap<String, u32>,
    /// Titres normalisés de toutes les œuvres de la base.
    known: &'a HashSet<String>,
}

/// Œuvres d'un genre, nombre d'œuvres par titre, et le même sans les
/// portages et versions d'un autre jeu.
type WorksOf = (Vec<Work>, HashMap<String, u32>, HashMap<String, u32>);

fn works_of(ctx: &mut Ctx, works: &str) -> Result<WorksOf, String> {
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
    // Jeux : portage ou version → jeu d'origine (IGDB).
    let mut origin_of: HashMap<String, String> = HashMap::new();
    for row in rows {
        let (id, name, notoriety, data) = row.map_err(|e| e.to_string())?;
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        for port in data["portages"].as_array().into_iter().flatten() {
            if let Some(port) = port.as_u64().map(|p| p.to_string()) {
                if port != id {
                    origin_of.insert(port, id.clone());
                }
            }
        }
        if let Some(parent) = data["version_de"].as_u64().map(|v| v.to_string()) {
            if parent != id {
                origin_of.insert(id.clone(), parent);
            }
        }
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
        let slug = data["slug"].as_str().unwrap_or_default().to_owned();
        let mut others = vec![name.clone()];
        others.extend(
            data["autres_noms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n.as_str())
                .map(str::to_owned),
        );
        all.push((
            Work {
                id,
                title,
                year,
                slug,
                others,
                origin: None,
            },
            notoriety,
        ));
    }
    let mut titles: HashMap<String, u32> = HashMap::new();
    let mut main: HashMap<String, u32> = HashMap::new();
    for (w, _) in &mut all {
        w.origin = origin_of.get(&w.id).cloned();
        let key = normalize(&w.title);
        if w.origin.is_none() {
            *main.entry(key.clone()).or_default() += 1;
        }
        *titles.entry(key).or_default() += 1;
    }
    let floor = (max as f64 / PLANCHER).max(1.0);
    let mut kept: Vec<(Work, i64)> = all
        .into_iter()
        .filter(|(_, n)| *n as f64 >= floor)
        .collect();
    kept.sort_by(|a, b| b.1.cmp(&a.1));
    Ok((kept.into_iter().map(|(w, _)| w).collect(), titles, main))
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

/// La BO d'une œuvre selon les règles du module, ou `None`, avec les
/// comptes de cette recherche. `same_title` : nombre d'œuvres de la base qui
/// ont ce titre (elle comprise) ; `composers` : ses compositeurs.
#[allow(clippy::too_many_arguments)]
fn search(
    mode: Mode,
    genre: i64,
    work: &Work,
    title: &str,
    same_title: u32,
    composers: &[String],
    known: &HashSet<String>,
    cache: &mut Cache,
) -> Result<(Option<Album>, Stats), String> {
    let mut stats = Stats::default();
    let wanted = normalize(title);
    if wanted.is_empty() {
        stats.no_title += 1;
        return Ok((None, stats));
    }
    let composers: Vec<String> = composers
        .iter()
        .map(|c| normalize(c))
        .filter(|c| !c.is_empty())
        .collect();
    // 1er chemin : le titre seul (le filtre « album:"…" » de Deezer ne
    // renvoie pas les BO : vérifié sur Interstellar).
    let mut candidates: Vec<(u8, i64)> = Vec::new();
    let mut same_name = false;
    collect(
        &format!("{API}/search/album?q={}&limit=100", encode(title)),
        mode,
        genre,
        &wanted,
        &composers,
        known,
        cache,
        &mut candidates,
        &mut same_name,
        &mut stats,
    )?;
    // 2e chemin : le titre avec chaque compositeur, seulement si Deezer a
    // des albums à ce titre mais aucun signé de lui (s'il n'en a aucun, une
    // recherche de plus ne servirait à rien).
    if same_name && !candidates.iter().any(|(rank, _)| *rank == 0) {
        for composer in composers.iter().take(2) {
            collect(
                &format!(
                    "{API}/search/album?q={}&limit=50",
                    encode(&format!("{title} {composer}"))
                ),
                mode,
                genre,
                &wanted,
                &composers,
                known,
                cache,
                &mut candidates,
                &mut same_name,
                &mut stats,
            )?;
        }
    }
    if !same_name {
        stats.no_title += 1;
        return Ok((None, stats));
    }
    candidates.sort();
    candidates.dedup_by_key(|(_, id)| *id);
    for (rank, id) in candidates {
        let detail = fetch(cache, &format!("{API}/album/{id}"))?;
        let date = detail["release_date"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let year: i32 = date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
        let playable = detail["tracks"]["data"].as_array().is_some_and(|t| {
            t.iter()
                .any(|t| !t["preview"].as_str().unwrap_or_default().is_empty())
        });
        // Titre unique dans la base : une date plus tardive est une
        // réédition. Remakes : même année, à un an près.
        let year_ok = if same_title > 1 {
            (year - work.year).abs() <= 1
        } else {
            year >= work.year - 1
        };
        if !year_ok {
            stats.year += 1;
        } else if !playable {
            stats.preview += 1;
        } else {
            stats.found += 1;
            if rank == 0 {
                stats.by_composer += 1;
            }
            let album = (
                id,
                detail["title"].as_str().unwrap_or_default().to_owned(),
                detail["artist"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                date,
            );
            return Ok((Some(album), stats));
        }
    }
    stats.refused += 1;
    Ok((None, stats))
}

/// Les albums d'une recherche Deezer qui portent le titre de l'œuvre
/// (`Mode::Exact`) ou dont le nom le contient (`Mode::Contains`), avec
/// leur rang : 0 signé du compositeur, 1 genre Films avec mention de BO,
/// 2 genre Films, 3 autre genre avec mention de BO ; autre genre sans
/// compositeur ni mention de BO : refusé (album sans rapport).
#[allow(clippy::too_many_arguments)]
fn collect(
    url: &str,
    mode: Mode,
    genre: i64,
    wanted: &str,
    composers: &[String],
    known: &HashSet<String>,
    cache: &mut Cache,
    candidates: &mut Vec<(u8, i64)>,
    same_name: &mut bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let found = fetch(cache, url)?;
    for album in found["data"].as_array().into_iter().flatten() {
        let title = album["title"].as_str().unwrap_or_default();
        let kept = match mode {
            // Règle d'origine : le nom, sans ses mentions de BO, est le titre.
            Mode::Exact => normalize(&strip_markers(title)) == wanted,
            Mode::Contains => contains_title(title, wanted, known),
        };
        if !kept {
            continue;
        }
        *same_name = true;
        let Some(id) = album["id"].as_i64() else {
            continue;
        };
        if candidates.iter().any(|(_, known)| *known == id) {
            continue;
        }
        let artist = format!(
            " {} ",
            normalize(album["artist"]["name"].as_str().unwrap_or_default())
        );
        let by_composer = composers.iter().any(|c| artist.contains(&format!(" {c} ")));
        let films = album["genre_id"].as_i64() == Some(genre);
        let declared = declares_soundtrack(title);
        let rank = if by_composer {
            0
        } else {
            match (films, declared) {
                (true, true) => 1,
                (true, false) => 2,
                (false, true) => 3,
                (false, false) => {
                    stats.genre += 1;
                    continue;
                }
            }
        };
        candidates.push((rank, id));
    }
    Ok(())
}

/// Façon de comparer le nom d'un album au titre de l'œuvre.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Le nom, sans ses mentions de BO, est le titre (règle d'origine).
    Exact,
    /// Le nom contient le titre (voir `contains_title`).
    Contains,
}

/// Réponses de Deezer déjà reçues pour une œuvre : une même recherche n'est
/// jamais demandée deux fois.
type Cache = HashMap<String, Value>;

fn fetch(cache: &mut Cache, url: &str) -> Result<Value, String> {
    if let Some(found) = cache.get(url) {
        return Ok(found.clone());
    }
    let found = deezer(url)?;
    cache.insert(url.to_owned(), found.clone());
    Ok(found)
}

/// La BO d'une œuvre, dans cet ordre (chaque étape seulement si les
/// précédentes n'ont rien trouvé) :
/// 1. la recherche d'origine, inchangée : titre original, puis ses autres
///    titres, nom de l'album identique au titre ;
/// 2. nom de l'album qui contient le titre : titre original, puis ses autres
///    titres (et, pour un jeu, ses autres noms IGDB) ;
/// 3. jeu d'origine qui porte le même nom que ses portages : comme un jeu au
///    nom unique (ses portages ne comptent pas comme d'autres jeux).
///
/// Autres titres : année exigée à un an près (un autre titre peut être celui
/// d'une autre œuvre).
fn search_all_titles(
    genre: i64,
    works: &str,
    work: &Work,
    composers: &[String],
    lists: &Lists,
) -> Result<(Option<Album>, Stats), String> {
    let key = normalize(&work.title);
    let same_title = lists.titles.get(&key).copied().unwrap_or(0);
    let own_title = lists.main.get(&key).copied().unwrap_or(0);
    let mut cache = Cache::new();
    let mut stats = Stats::default();
    let mut first = true;
    let mut found = |album: Option<Album>,
                     other: Stats,
                     other_title: bool,
                     contains: bool,
                     stats: &mut Stats|
     -> Option<Album> {
        if first {
            // La première recherche donne les comptes de l'œuvre.
            first = false;
            *stats = other;
            if album.is_some() && contains {
                stats.by_contains += 1;
            }
            return album;
        }
        // Albums refusés : comptés ; l'œuvre, elle, n'est comptée qu'une fois.
        stats.genre += other.genre;
        stats.year += other.year;
        stats.preview += other.preview;
        if album.is_some() {
            stats.found += 1;
            stats.by_composer += other.by_composer;
            if other_title {
                stats.by_other_title += 1;
            }
            if contains {
                stats.by_contains += 1;
            }
            stats.no_title = 0;
            stats.refused = 0;
        }
        album
    };
    let (today, extra) = other_titles(works, work)?;
    // 1. Recherche d'origine.
    let (album, other) = search(
        Mode::Exact,
        genre,
        work,
        &work.title,
        same_title,
        composers,
        lists.known,
        &mut cache,
    )?;
    if let Some(album) = found(album, other, false, false, &mut stats) {
        return Ok((Some(album), stats));
    }
    for title in &today {
        let (album, other) = search(
            Mode::Exact,
            genre,
            work,
            title,
            2,
            composers,
            lists.known,
            &mut cache,
        )?;
        if let Some(album) = found(album, other, true, false, &mut stats) {
            return Ok((Some(album), stats));
        }
    }
    // 2. Nom qui contient le titre.
    let titles = std::iter::once((&work.title, same_title, false))
        .chain(today.iter().chain(&extra).map(|t| (t, 2, true)));
    for (title, same, other_title) in titles {
        let (album, other) = search(
            Mode::Contains,
            genre,
            work,
            title,
            same,
            composers,
            lists.known,
            &mut cache,
        )?;
        if let Some(album) = found(album, other, other_title, true, &mut stats) {
            return Ok((Some(album), stats));
        }
    }
    // 3. Jeu d'origine du même nom que ses portages.
    if works == "jeux" && work.origin.is_none() && same_title > 1 && own_title == 1 {
        for mode in [Mode::Exact, Mode::Contains] {
            let (album, other) = search(
                mode,
                genre,
                work,
                &work.title,
                1,
                composers,
                lists.known,
                &mut cache,
            )?;
            if let Some(album) = found(album, other, false, mode == Mode::Contains, &mut stats) {
                return Ok((Some(album), stats));
            }
        }
    }
    Ok((None, stats))
}

/// Autres titres d'une œuvre, différents du titre original :
/// - ceux de la recherche d'origine : le titre de la base (français ; pour
///   un jeu, son nom), puis le titre américain ou anglais de TMDB pour les
///   films et les séries ; au plus `OTHER_TITLES` ;
/// - en plus, pour un jeu : ses autres noms IGDB utilisables (voir
///   `game_title`) ; au plus `OTHER_TITLES`.
fn other_titles(works: &str, work: &Work) -> Result<(Vec<String>, Vec<String>), String> {
    let mut titles: Vec<String> = work.others.iter().take(1).cloned().collect();
    let url = match works {
        "films" => Some(format!(
            "https://api.themoviedb.org/3/movie/{}/alternative_titles?api_key={}",
            work.id,
            crate::tmdb::key()?
        )),
        "series" => Some(format!(
            "https://api.themoviedb.org/3/tv/{}/alternative_titles?api_key={}",
            work.id,
            crate::tmdb::key()?
        )),
        _ => None,
    };
    if let Some(url) = url {
        // Œuvre supprimée de TMDB : pas d'autre titre.
        let found = http::get_json_opt(&url, &[])?.unwrap_or(Value::Null);
        // Films : « titles » ; séries : « results ».
        let list: Vec<&Value> = found["titles"]
            .as_array()
            .or_else(|| found["results"].as_array())
            .into_iter()
            .flatten()
            .collect();
        for country in ["US", "GB"] {
            titles.extend(
                list.iter()
                    .filter(|t| t["iso_3166_1"].as_str() == Some(country))
                    .filter_map(|t| t["title"].as_str())
                    .map(str::to_owned),
            );
        }
    }
    let mut seen = vec![normalize(&work.title)];
    let mut today = Vec::new();
    for title in titles {
        let key = normalize(&title);
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        today.push(title);
        if today.len() == OTHER_TITLES {
            break;
        }
    }
    let mut extra = Vec::new();
    if works == "jeux" {
        for name in work.others.iter().skip(1).filter(|n| game_title(n)) {
            let key = normalize(name);
            if key.is_empty() || seen.contains(&key) {
                continue;
            }
            seen.push(key);
            extra.push(name.clone());
            if extra.len() == OTHER_TITLES {
                break;
            }
        }
    }
    Ok((today, extra))
}

/// Autre nom de jeu utilisable pour chercher sa BO : lettres latines, pas
/// un nom de fichier (« portal2.exe »), pas un sigle (« RDR2 » : un seul mot
/// de 6 caractères au plus).
fn game_title(name: &str) -> bool {
    let name = name.trim();
    let latin = name
        .chars()
        .all(|c| c.is_ascii() || ('\u{c0}'..='\u{24f}').contains(&c));
    let file = name.to_lowercase().ends_with(".exe");
    let acronym = !name.contains(' ') && name.chars().count() <= 6;
    latin && !file && !acronym
}

/// Le nom d'un album contient-il le titre de l'œuvre (`wanted`, déjà
/// normalisé), en mots entiers ? Non si, à un endroit où il apparaît, le
/// titre fait partie du titre d'une autre œuvre de la base (`known`) :
/// « The Dark Knight » pour « Dark », « Portal 2 » pour « Portal ».
fn contains_title(album: &str, wanted: &str, known: &HashSet<String>) -> bool {
    let name = normalize(album);
    let words: Vec<&str> = name.split(' ').collect();
    let title: Vec<&str> = wanted.split(' ').collect();
    let len = title.len();
    if wanted.is_empty() || words.len() < len {
        return false;
    }
    let mut found = false;
    for start in 0..=words.len() - len {
        if words[start..start + len] != title[..] {
            continue;
        }
        found = true;
        for from in 0..=start {
            for to in start + len..=words.len() {
                if to - from > len && known.contains(&words[from..to].join(" ")) {
                    return false;
                }
            }
        }
    }
    found
}

/// Jeux : un portage ou une version sans BO à lui reçoit celle de son jeu
/// d'origine (même jeu, même musique).
fn copy_ports(ctx: &mut Ctx, theme: &'static str, all: &[Work]) -> Res {
    // Portages et versions déjà cherchés (avec ou sans BO à eux).
    let mut ports = Vec::new();
    for work in all {
        if let Some(origin) = &work.origin {
            if ctx.db.done(&step(theme, &work.id))? {
                ports.push((work.id.clone(), origin.clone()));
            }
        }
    }
    let mut copies = Vec::new();
    {
        let conn = ctx.db.conn();
        let mut get = conn
            .prepare("SELECT name, link, data FROM items WHERE theme = ?1 AND id = ?2 LIMIT 1")
            .map_err(|e| e.to_string())?;
        for (id, origin) in &ports {
            let own = get
                .query_map([theme, id.as_str()], |_| Ok(()))
                .map_err(|e| e.to_string())?
                .next()
                .is_some();
            if own {
                continue;
            }
            let from = get
                .query_map([theme, origin.as_str()], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?
                .next()
                .transpose()
                .map_err(|e| e.to_string())?;
            if let Some((name, link, data)) = from {
                copies.push(Item {
                    theme,
                    subset: "tous".to_owned(),
                    id: id.clone(),
                    name,
                    notoriety: 0,
                    link,
                    data,
                });
            }
        }
    }
    let count = copies.len();
    for item in copies {
        let done = step(theme, &item.id);
        ctx.db.save_step(&done, &[item])?;
    }
    if count > 0 {
        println!("BO (jeux) : {count} portages reçoivent la BO de leur jeu d'origine.");
    }
    Ok(())
}

/// Compositeurs d'une œuvre : TMDB pour les films et les séries
/// (« Original Music Composer », sinon « Music »), Wikidata pour les jeux.
fn composers(
    works: &str,
    work: &Work,
    games: &HashMap<String, Vec<String>>,
) -> Result<Vec<String>, String> {
    let url = match works {
        "films" => format!(
            "https://api.themoviedb.org/3/movie/{}/credits?api_key={}",
            work.id,
            crate::tmdb::key()?
        ),
        "series" => format!(
            "https://api.themoviedb.org/3/tv/{}/aggregate_credits?api_key={}",
            work.id,
            crate::tmdb::key()?
        ),
        _ => return Ok(games.get(&work.slug).cloned().unwrap_or_default()),
    };
    // Œuvre supprimée de TMDB : aucun compositeur connu.
    let Some(credits) = http::get_json_opt(&url, &[])? else {
        return Ok(Vec::new());
    };
    let mut original = Vec::new();
    let mut music = Vec::new();
    for person in credits["crew"].as_array().into_iter().flatten() {
        let name = person["name"].as_str().unwrap_or_default().to_owned();
        if name.is_empty() {
            continue;
        }
        // Films : « job » ; séries : liste « jobs ».
        let mut jobs: Vec<&str> = person["job"].as_str().into_iter().collect();
        for job in person["jobs"].as_array().into_iter().flatten() {
            jobs.extend(job["job"].as_str());
        }
        if jobs.contains(&"Original Music Composer") && !original.contains(&name) {
            original.push(name);
        } else if jobs.contains(&"Music") && !music.contains(&name) {
            music.push(name);
        }
    }
    Ok(if original.is_empty() { music } else { original })
}

/// Compositeurs des jeux selon Wikidata, par identifiant IGDB textuel.
fn game_composers() -> Result<HashMap<String, Vec<String>>, String> {
    let rows = wd::query_all(
        "SELECT ?slug ?nom WHERE {
           ?jeu wdt:P5794 ?slug ; wdt:P86 ?compositeur .
           ?compositeur rdfs:label ?nom .
           FILTER(LANG(?nom) = \"en\")
         }",
        "compositeurs des jeux",
    )?;
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        if let (Some(slug), Some(name)) = (row.get("slug"), row.get("nom")) {
            let names = out.entry(slug.clone()).or_default();
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    println!(
        "BO (jeux) : compositeur connu par Wikidata pour {} jeux.",
        out.len()
    );
    Ok(out)
}

/// Le titre d'album se déclare-t-il lui-même BO ?
fn declares_soundtrack(title: &str) -> bool {
    let t = format!(" {} ", normalize(title));
    SOUNDTRACK_WORDS
        .iter()
        .any(|m| t.contains(&format!(" {m} ")))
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
    fn nom_qui_contient_le_titre() {
        let known: HashSet<String> = [
            "dark",
            "the dark",
            "the dark knight",
            "portal",
            "portal 2",
            "better call saul",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect();
        let c = |album: &str, wanted: &str| contains_title(album, wanted, &known);
        assert!(c(
            "Better Call Saul, Vol. 1 (Original Score from the TV Series)",
            "better call saul"
        ));
        assert!(c(
            "The Music of Red Dead Redemption 2 (Original Score)",
            "red dead redemption 2"
        ));
        assert!(c(
            "Portal 2: Songs to Test By (Original Game Soundtrack)",
            "portal 2"
        ));
        assert!(!c(
            "Portal 2: Songs to Test By (Original Game Soundtrack)",
            "portal"
        ));
        assert!(!c(
            "The Dark Knight (Original Motion Picture Soundtrack)",
            "dark"
        ));
        assert!(!c("The Dark, Vol. 1", "dark"));
        assert!(c("The Dark, Vol. 1", "the dark"));
        assert!(!c("Darkness Falls", "dark"));
        assert!(c("Dark (Original Music from the Netflix Series)", "dark"));
    }

    #[test]
    fn autres_noms_de_jeux() {
        assert!(game_title("The Elder Scrolls 5: Skyrim"));
        assert!(game_title("Pokémon Rouge"));
        assert!(!game_title("portal2.exe"));
        assert!(!game_title("RDR2"));
        assert!(!game_title("荒野大镖客2"));
        assert!(!game_title("포털 2"));
    }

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
            (
                "Interstellar (Original Motion Picture Soundtrack) (Expanded Edition)",
                "interstellar",
            ),
            (
                "Interstellar Tribute (Piano Collection)",
                "interstellar tribute piano collection",
            ),
            ("Up (Live)", "up live"),
        ] {
            assert_eq!(normalize(&strip_markers(album)), title, "{album}");
        }
    }

    #[test]
    fn bo_declaree() {
        assert!(declares_soundtrack(
            "Guardians of the Galaxy (Original Motion Picture Soundtrack)"
        ));
        assert!(declares_soundtrack("Amélie (Bande originale du film)"));
        assert!(declares_soundtrack(
            "Inception (Music from the Motion Picture)"
        ));
        assert!(!declares_soundtrack("Up (Deluxe Edition)"));
        assert!(!declares_soundtrack("Halloween"));
    }

    #[test]
    fn adresse_encodee() {
        assert_eq!(encode("Le Fabuleux Destin"), "Le%20Fabuleux%20Destin");
    }
}
