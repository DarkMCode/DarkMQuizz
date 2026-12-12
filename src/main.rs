//! Outil (temporaire) qui construit **la base de notoriété** du jeu
//! DarkMQuizz, sur GitHub Actions.
//!
//! - **Tous** les éléments de **tous** les thèmes, classés par difficulté
//!   dans chaque plus petit sous-ensemble (5 tranches : 1 = très facile …
//!   5 = expert).
//! - Notoriété : les votes en priorité (TMDB, IGDB, Deezer, iNaturalist) ;
//!   sinon les visites Wikipédia, toutes langues additionnées (fichiers
//!   publics de Wikimédia).
//! - Respecte les limites et les temps d'attente de chaque site ; s'arrête
//!   avant la limite de temps de GitHub et reprend au lancement suivant ;
//!   affiche son avancement ; note chaque erreur dans `journal/erreurs.log`.
//! - À chaque lancement : `sortie/notoriete.db` (la base, même pas encore
//!   complète) et, une fois complète, `sortie/ajouts-….json` (seulement ce
//!   qui a changé).

mod aop;
mod bo;
mod db;
mod deezer;
mod geo;
mod http;
mod igdb;
mod inat;
mod pokeapi;
mod tmdb;
mod views;
mod wd;
mod wikidata;

use std::{
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Pourquoi une source s'arrête avant la fin.
#[derive(Debug)]
pub enum Stop {
    /// Plus de temps pour ce lancement : la suite au prochain.
    Time,
    /// Une erreur (notée dans le journal).
    Fail(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Stop::Fail(e)
    }
}

impl From<&str> for Stop {
    fn from(e: &str) -> Self {
        Stop::Fail(e.to_owned())
    }
}

pub type Res<T = ()> = Result<T, Stop>;

/// Heure limite de ce lancement.
fn deadline() -> &'static Option<Instant> {
    static DEADLINE: OnceLock<Option<Instant>> = OnceLock::new();
    DEADLINE.get_or_init(|| {
        std::env::var("TEMPS_MAX_MINUTES")
            .ok()
            .and_then(|m| m.trim().parse::<u64>().ok())
            .map(|m| Instant::now() + Duration::from_secs(m * 60))
    })
}

/// Reste-t-il du temps ? Sinon, on s'arrête proprement (tout ce qui est fini
/// est déjà enregistré).
pub fn time_left() -> Res {
    match deadline() {
        Some(d) if Instant::now() >= *d => Err(Stop::Time),
        _ => Ok(()),
    }
}

/// Minutes restantes (pour ne pas commencer un très long téléchargement trop
/// tard).
pub fn minutes_left() -> u64 {
    match deadline() {
        Some(d) => d.saturating_duration_since(Instant::now()).as_secs() / 60,
        None => u64::MAX,
    }
}

/// Date du jour (UTC) : (année, mois, « AAAA-MM-JJ », « AAAA-MM-JJTHH:MM »).
pub fn today() -> (u32, u32, String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let stamp = format!("{date}T{:02}:{:02}", secs / 3600 % 24, secs / 60 % 60);
    (year as u32, month as u32, date, stamp)
}

/// Journal des erreurs (`journal/erreurs.log`), aussi affiché.
pub fn log(message: &str) {
    use std::io::Write;
    eprintln!("ERREUR : {message}");
    let dir = PathBuf::from("journal");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("erreurs.log"))
    {
        let (_, _, _, stamp) = today();
        let _ = writeln!(file, "{stamp} UTC  {message}");
    }
}

/// Dossier des gros fichiers temporaires (téléchargements).
pub fn temp_dir() -> PathBuf {
    std::env::var("DOSSIER_TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
}

/// Ce dont les sources ont besoin.
pub struct Ctx {
    pub db: db::Db,
    pub year: u32,
    pub month: u32,
    /// La base a déjà été complète une fois (mises à jour seulement).
    pub complete: bool,
}

/// Une source : sa vérification de départ et sa construction.
struct Source {
    name: &'static str,
    check: fn() -> Result<(), String>,
    build: fn(&mut Ctx) -> Res,
}

fn sources() -> Vec<Source> {
    vec![
        Source {
            name: "Films (TMDB)",
            check: tmdb::check,
            build: |c| tmdb::build(c, tmdb::Kind::Movie),
        },
        Source {
            name: "Séries (TMDB)",
            check: tmdb::check,
            build: |c| tmdb::build(c, tmdb::Kind::Tv),
        },
        Source {
            name: "Jeux vidéo (IGDB)",
            check: igdb::check,
            build: igdb::build,
        },
        Source {
            name: "Pokémon (PokéAPI)",
            check: pokeapi::check,
            build: pokeapi::build,
        },
        Source {
            name: "Fromages, vins… AOP (eAmbrosia)",
            check: aop::check,
            build: aop::build,
        },
        Source {
            name: "Pays, régions, États (Wikidata)",
            check: wd::check,
            build: geo::build,
        },
        Source {
            name: "Visites Wikipédia (Wikimédia)",
            check: views::check,
            build: views::build,
        },
        Source {
            name: "Thèmes Wikidata (célébrités, monuments…)",
            check: wd::check,
            build: wikidata::build,
        },
        Source {
            name: "Musique (Deezer)",
            check: deezer::check,
            build: deezer::build,
        },
        Source {
            name: "Bandes originales (Deezer)",
            check: bo::check,
            build: bo::build,
        },
        Source {
            name: "Animaux (iNaturalist)",
            check: inat::check,
            build: inat::build,
        },
    ]
}

/// Toutes les 10 minutes, copie cohérente de l'avancement de ce lancement
/// dans `copy` (remplacée d'un coup) : le fichier de lancement l'envoie sur
/// GitHub. Une erreur est affichée et la copie retentée 10 minutes après.
fn save_progress_regularly(file: PathBuf, copy: PathBuf) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(600));
        let tmp = copy.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let result = rusqlite::Connection::open(&file)
            .and_then(|c| {
                c.execute_batch("PRAGMA busy_timeout = 30000")?;
                c.execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
            })
            .map_err(|e| e.to_string())
            .and_then(|_| std::fs::rename(&tmp, &copy).map_err(|e| e.to_string()));
        if let Err(e) = result {
            let e = format!("avancement non copié (nouvel essai dans 10 minutes) : {e}");
            println!("  ERREUR : {e}");
            log(&e);
        }
    });
}

fn run() -> Result<bool, String> {
    let (year, month, date, stamp) = today();
    let path = PathBuf::from("travail").join("base.db");
    println!("Base de notoriété — lancement du {stamp} UTC");
    if let Ok(m) = std::env::var("TEMPS_MAX_MINUTES") {
        println!("Temps maximum pour ce lancement : {m} min (la suite au lancement suivant).");
    }
    let mut db = db::Db::open(&path, &stamp)?;
    // Avancement des lancements annulés (rien n'est perdu), puis
    // enregistrement de celui-ci toutes les 10 minutes.
    let dir = PathBuf::from("travail");
    db.replay_progress(&dir.join("reprises"))?;
    db.record_progress(&dir.join("avancement.db"))?;
    save_progress_regularly(dir.join("avancement.db"), dir.join("avancement-envoi.db"));
    let complete = db.meta("date")?.is_some();
    let mut ctx = Ctx {
        db,
        year,
        month,
        complete,
    };
    if complete {
        println!(
            "Base déjà complète : mise à jour (nouveautés et notoriété des entrées récentes)."
        );
    }
    let sources = sources();

    // 1. Vérification de départ : une demande par source.
    println!("\nVérification des sources :");
    let mut ok = Vec::new();
    for source in &sources {
        match (source.check)() {
            Ok(()) => {
                println!("  OK      {}", source.name);
                ok.push(true);
            }
            Err(e) => {
                println!("  ÉCHEC   {} : {e}", source.name);
                log(&format!("vérification {} : {e}", source.name));
                ok.push(false);
            }
        }
    }
    println!();

    // 2. Construction : une source en erreur n'arrête pas les autres.
    let mut report = Vec::new();
    let mut all_done = true;
    for (source, ok) in sources.iter().zip(ok) {
        if !ok {
            report.push(format!("  ÉCHEC     {} (vérification)", source.name));
            all_done = false;
            continue;
        }
        if time_left().is_err() {
            report.push(format!("  À SUIVRE  {}", source.name));
            all_done = false;
            continue;
        }
        println!("=== {} ===", source.name);
        match (source.build)(&mut ctx) {
            Ok(()) => report.push(format!("  FINI      {}", source.name)),
            Err(Stop::Time) => {
                report.push(format!("  À SUIVRE  {} (temps écoulé)", source.name));
                all_done = false;
            }
            Err(Stop::Fail(e)) => {
                log(&format!("{} : {e}", source.name));
                report.push(format!("  ÉCHEC     {} : {e}", source.name));
                all_done = false;
            }
        }
    }

    // 3. Classement par difficulté de tous les thèmes.
    for theme in ctx.db.themes()? {
        ctx.db.classify(&theme)?;
    }

    println!("\nBilan :");
    for line in &report {
        println!("{line}");
    }
    println!("\nÉléments par thème :");
    for theme in ctx.db.themes()? {
        println!("  {theme:<14} {}", ctx.db.count(&theme)?);
    }

    // 4. Sorties pour le jeu.
    let out = PathBuf::from("sortie");
    if all_done && !complete {
        ctx.db.set_meta("date", &date)?;
        ctx.db.set_meta("export", &stamp)?;
        ctx.db.export(&out.join("notoriete.db"))?;
        println!("\nBase complète, à jour au {date} : sortie/notoriete.db");
    } else if complete {
        if all_done {
            ctx.db.set_meta("date", &date)?;
        }
        let since = ctx.db.meta("export")?.unwrap_or_default();
        let (count, json) = ctx.db.changes_since(&since)?;
        if count > 0 {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            let name = format!("ajouts-{}.json", stamp.replace(':', "h"));
            std::fs::write(out.join(&name), json).map_err(|e| e.to_string())?;
            ctx.db.set_meta("export", &stamp)?;
            ctx.db.export(&out.join("notoriete.db"))?;
            println!("\n{count} entrées nouvelles ou modifiées : sortie/{name}");
        } else {
            println!("\nAucun changement depuis la dernière publication.");
        }
    } else {
        // Pas encore complète : publiée quand même, avec tout ce qui est déjà
        // fait, pour que le jeu s'en serve sans attendre la fin ; seulement si
        // quelque chose a changé depuis la dernière publication.
        let since = ctx.db.meta("export")?.unwrap_or_default();
        let (count, _) = ctx.db.changes_since(&since)?;
        if count > 0 {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            ctx.db.set_meta("export", &stamp)?;
            ctx.db.export(&out.join("notoriete.db"))?;
            println!(
                "\nBase pas encore complète : {count} entrées nouvelles ou modifiées, publiée ; le lancement suivant reprendra la suite."
            );
        } else {
            println!(
                "\nBase pas encore complète, aucun changement depuis la dernière publication : rien à publier."
            );
        }
    }
    Ok(all_done)
}

fn main() {
    let _ = std::fs::remove_file("a_suivre");
    match run() {
        // Travail pas fini : le lancement suivant démarre dès la fin de
        // celui-ci (fichier lu par GitHub Actions).
        Ok(false) => {
            let _ = std::fs::write("a_suivre", "");
        }
        Ok(true) => {}
        Err(e) => {
            log(&e);
            let _ = std::fs::write("a_suivre", "");
            eprintln!("Le lancement suivant reprendra là où celui-ci s'est arrêté.");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_du_jour_bien_formee() {
        let (year, month, date, stamp) = today();
        assert!(year >= 2024);
        assert!((1..=12).contains(&month));
        assert_eq!(date.len(), 10);
        assert_eq!(stamp.len(), 16);
        assert_eq!(&date[..4], year.to_string());
    }
}
