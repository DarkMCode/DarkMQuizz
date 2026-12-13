//! Films et séries (TMDB) : **toutes** les œuvres de chaque genre, année par
//! année (mois par mois si une année en a trop), avec leur nombre de votes
//! (la notoriété). Sous-ensembles : genre et décennie (les critères du jeu).
//!
//! Mise à jour : les deux dernières années chaque mois (nouveautés, votes des
//! œuvres récentes), tout le reste une fois par an.

use serde_json::json;

use crate::{db::Item, http, time_left, Ctx, Res};

const API: &str = "https://api.themoviedb.org/3";
/// TMDB ne donne pas plus de 500 pages (10 000 œuvres) par recherche.
const MAX_PAGES: u64 = 500;
/// Premières années couvertes (décennies du jeu : années 70 à aujourd'hui).
const FIRST_YEAR: u32 = 1970;

#[derive(Clone, Copy)]
pub enum Kind {
    Movie,
    Tv,
}

impl Kind {
    fn theme(self) -> &'static str {
        match self {
            Kind::Movie => "films",
            Kind::Tv => "series",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Kind::Movie => "movie",
            Kind::Tv => "tv",
        }
    }
    fn date_param(self) -> &'static str {
        match self {
            Kind::Movie => "primary_release_date",
            Kind::Tv => "first_air_date",
        }
    }
    /// Genres TMDB (les mêmes que le jeu).
    fn genres(self) -> &'static [u64] {
        match self {
            Kind::Movie => &[
                28, 12, 16, 35, 80, 99, 18, 10751, 14, 36, 27, 10402, 9648, 10749, 878, 10770, 53,
                10752, 37,
            ],
            Kind::Tv => &[
                10759, 16, 35, 80, 99, 18, 10751, 10762, 9648, 10763, 10764, 10765, 10766, 10767,
                10768, 37,
            ],
        }
    }
}

pub(crate) fn key() -> Result<String, String> {
    std::env::var("TMDB_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .map(|k| k.trim().to_owned())
        .ok_or_else(|| "clé TMDB absente (secret TMDB_API_KEY)".to_owned())
}

fn last_day(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Une page : (œuvres, pages, œuvres en tout).
fn page(
    kind: Kind,
    genre: u64,
    from: &str,
    to: &str,
    page: u64,
) -> Result<(Vec<serde_json::Value>, u64, u64), String> {
    let p = kind.date_param();
    let url = format!(
        "{API}/discover/{}?api_key={}&language=fr-FR&sort_by=vote_count.desc\
         &include_adult=false&with_genres={genre}&{p}.gte={from}&{p}.lte={to}&page={page}",
        kind.path(),
        key()?
    );
    let json = http::get_json(&url, &[])?;
    let pages = json["total_pages"].as_u64().unwrap_or(0);
    let total = json["total_results"].as_u64().unwrap_or(0);
    let results = json["results"].as_array().cloned().unwrap_or_default();
    Ok((results, pages, total))
}

fn items(kind: Kind, genre: u64, results: &[serde_json::Value]) -> Vec<Item> {
    let theme = kind.theme();
    let (title_key, original_key, date_key) = match kind {
        Kind::Movie => ("title", "original_title", "release_date"),
        Kind::Tv => ("name", "original_name", "first_air_date"),
    };
    results
        .iter()
        .filter_map(|r| {
            let id = r["id"].as_u64()?;
            let name = r[title_key]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| r[original_key].as_str())?
                .trim()
                .to_owned();
            let date = r[date_key].as_str().unwrap_or_default();
            let year: Option<u32> = date.get(..4).and_then(|y| y.parse().ok());
            let decade = year.map(|y| y / 10 * 10)?;
            Some(Item {
                theme,
                subset: format!("genre={genre};decennie={decade}"),
                id: id.to_string(),
                name,
                notoriety: r["vote_count"].as_u64().unwrap_or(0),
                link: r["poster_path"].as_str().unwrap_or_default().to_owned(),
                data: json!({
                    "date": date,
                    "original": r[original_key].as_str(),
                    "language": r["original_language"].as_str(),
                    "genres": r["genre_ids"],
                })
                .to_string(),
            })
        })
        .collect()
}

/// Toutes les pages d'une période (`label` sert aux étapes).
fn period(ctx: &mut Ctx, kind: Kind, genre: u64, from: &str, to: &str, label: &str) -> Res<bool> {
    let theme = kind.theme();
    let mut pages = 1;
    let mut p = 1;
    while p <= pages.min(MAX_PAGES) {
        let step = format!("{label}:{p}");
        if ctx.db.done(&step)? && p > 1 {
            p += 1;
            continue;
        }
        time_left()?;
        let (results, total_pages, total) = page(kind, genre, from, to, p)?;
        if p == 1 && total > MAX_PAGES * 20 {
            // Trop d'œuvres pour une seule recherche : à découper.
            return Ok(false);
        }
        pages = total_pages.max(1);
        let found = items(kind, genre, &results);
        ctx.db.save_step(&step, &found)?;
        if p == 1 || p % 50 == 0 || p == pages {
            println!(
                "  [{theme}] genre {genre}, {from} → {to}, page {p}/{pages} — {} éléments en tout",
                ctx.db.count(theme)?
            );
        }
        if results.len() < 20 {
            break;
        }
        p += 1;
    }
    Ok(true)
}

pub fn build(ctx: &mut Ctx, kind: Kind) -> Res {
    let theme = kind.theme();
    let mut work = false;
    for genre in kind.genres() {
        for year in FIRST_YEAR..=ctx.year {
            // Les deux dernières années revues chaque mois, les autres chaque
            // année.
            let cycle = if year + 1 >= ctx.year {
                format!("{}-{:02}", ctx.year, ctx.month)
            } else {
                ctx.year.to_string()
            };
            let label = format!("{theme}:{genre}:{year}:{cycle}");
            let year_step = format!("{label}:fini");
            if ctx.db.done(&year_step)? {
                continue;
            }
            work = true;
            let whole = period(
                ctx,
                kind,
                *genre,
                &format!("{year}-01-01"),
                &format!("{year}-12-31"),
                &label,
            )?;
            if !whole {
                for month in 1..=12 {
                    let from = format!("{year}-{month:02}-01");
                    let to = format!("{year}-{month:02}-{:02}", last_day(year, month));
                    period(ctx, kind, *genre, &from, &to, &format!("{label}:{month}"))?;
                }
            }
            ctx.db.mark(&year_step)?;
        }
    }
    if !work {
        println!(
            "Déjà à jour ce mois-ci ({} éléments).",
            ctx.db.count(theme)?
        );
    }
    Ok(())
}

/// Vérification de départ : une seule demande.
pub fn check() -> Result<(), String> {
    let url = format!("{API}/genre/movie/list?api_key={}&language=fr-FR", key()?);
    let json = http::get_json(&url, &[])?;
    if json["genres"].as_array().is_some_and(|g| !g.is_empty()) {
        Ok(())
    } else {
        Err("réponse inattendue de TMDB (pas de genres)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fins_de_mois() {
        assert_eq!(last_day(2024, 2), 29);
        assert_eq!(last_day(2026, 2), 28);
        assert_eq!(last_day(2026, 11), 30);
    }
}
