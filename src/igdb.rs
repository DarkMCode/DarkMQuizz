//! Jeux vidéo (IGDB) : **tous** les jeux, avec leur nombre de notes (la
//! notoriété). Sous-ensembles : genre, décennie et plateforme (les critères
//! du jeu). Mise à jour chaque mois : les jeux ajoutés ou modifiés depuis.

use std::sync::OnceLock;

use serde_json::json;

use crate::{db::Item, http, time_left, Ctx, Res};

const API: &str = "https://api.igdb.com/v4";
const PAGE: usize = 500;

/// Étape faite une fois tous les jeux relus avec leurs portages et leur jeu
/// d'origine (pour les BO : même jeu, même musique).
pub const PORTS_STEP: &str = "igdb:portages-lus";

fn credentials() -> Result<(String, String), String> {
    let id = std::env::var("TWITCH_CLIENT_ID").unwrap_or_default();
    let secret = std::env::var("TWITCH_CLIENT_SECRET").unwrap_or_default();
    if id.trim().is_empty() || secret.trim().is_empty() {
        return Err("clés Twitch absentes (secrets TWITCH_CLIENT_ID, TWITCH_CLIENT_SECRET)".into());
    }
    Ok((id.trim().to_owned(), secret.trim().to_owned()))
}

/// Jeton d'accès (demandé une fois par lancement).
fn token() -> Result<String, String> {
    static TOKEN: OnceLock<String> = OnceLock::new();
    if let Some(t) = TOKEN.get() {
        return Ok(t.clone());
    }
    let (id, secret) = credentials()?;
    let url = format!(
        "https://id.twitch.tv/oauth2/token?client_id={id}&client_secret={secret}&grant_type=client_credentials"
    );
    let json = http::post_json(&url, &[], "")?;
    let value = json["access_token"]
        .as_str()
        .ok_or("jeton Twitch refusé")?
        .to_owned();
    let _ = TOKEN.set(value.clone());
    Ok(value)
}

fn query(endpoint: &str, body: &str) -> Result<Vec<serde_json::Value>, String> {
    let (id, _) = credentials()?;
    let auth = format!("Bearer {}", token()?);
    let json = http::post_json(
        &format!("{API}/{endpoint}"),
        &[("Client-ID", &id), ("Authorization", &auth)],
        body,
    )?;
    json.as_array()
        .cloned()
        .ok_or_else(|| format!("IGDB : réponse inattendue ({endpoint})"))
}

pub fn check() -> Result<(), String> {
    let games = query("games", "fields id; limit 1;")?;
    if games.is_empty() {
        Err("IGDB : réponse vide".into())
    } else {
        Ok(())
    }
}

/// Noms des genres et plateformes (pour le jeu).
fn save_names(ctx: &mut Ctx) -> Res {
    let mut names = Vec::new();
    for (endpoint, prefix) in [("genres", "igdb-genre"), ("platforms", "igdb-plateforme")] {
        let mut offset = 0;
        loop {
            let list = query(
                endpoint,
                &format!("fields id,name; sort id asc; limit {PAGE}; offset {offset};"),
            )?;
            for g in &list {
                if let (Some(id), Some(name)) = (g["id"].as_u64(), g["name"].as_str()) {
                    names.push((format!("{prefix}:{id}"), name.to_owned()));
                }
            }
            if list.len() < PAGE {
                break;
            }
            offset += PAGE;
        }
    }
    ctx.db.save_names(&names)?;
    Ok(())
}

fn ids(value: &serde_json::Value) -> Vec<u64> {
    value
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
        .unwrap_or_default()
}

fn items(game: &serde_json::Value) -> Vec<Item> {
    let (Some(id), Some(name)) = (game["id"].as_u64(), game["name"].as_str()) else {
        return Vec::new();
    };
    let date = game["first_release_date"].as_i64();
    // Année à partir de la date (secondes depuis 1970).
    let year = date.map(year_of);
    let decade = year
        .map(|y| (y / 10 * 10).to_string())
        .unwrap_or_else(|| "inconnue".to_owned());
    let genres: Vec<String> = match ids(&game["genres"]) {
        g if g.is_empty() => vec!["aucun".to_owned()],
        g => g.iter().map(u64::to_string).collect(),
    };
    let platforms: Vec<String> = match ids(&game["platforms"]) {
        p if p.is_empty() => vec!["aucune".to_owned()],
        p => p.iter().map(u64::to_string).collect(),
    };
    let others: Vec<&str> = game["alternative_names"]
        .as_array()
        .map(|a| a.iter().filter_map(|n| n["name"].as_str()).collect())
        .unwrap_or_default();
    let data = json!({
        "annee": year,
        "autres_noms": others,
        "genres": ids(&game["genres"]),
        "plateformes": ids(&game["platforms"]),
        "slug": game["slug"].as_str(),
        // Portages de ce jeu, et jeu d'origine s'il en est une version.
        "portages": ids(&game["ports"]),
        "version_de": game["version_parent"].as_u64(),
    })
    .to_string();
    let link = game["cover"]["image_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let notoriety = game["total_rating_count"].as_u64().unwrap_or(0);
    let mut out = Vec::with_capacity(genres.len() * platforms.len());
    for g in &genres {
        for p in &platforms {
            out.push(Item {
                theme: "jeux",
                subset: format!("genre={g};decennie={decade};plateforme={p}"),
                id: id.to_string(),
                name: name.trim().to_owned(),
                notoriety,
                link: link.clone(),
                data: data.clone(),
            });
        }
    }
    out
}

/// Année (UTC) d'une date en secondes depuis 1970.
fn year_of(secs: i64) -> i64 {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(month <= 2)
}

pub fn build(ctx: &mut Ctx) -> Res {
    // Une fois : tous les jeux sont relus pour connaître leurs portages.
    let ports_read = ctx.db.done(PORTS_STEP)?;
    let cycle = if !ports_read {
        "portages".to_owned()
    } else if ctx.complete {
        format!("{}-{:02}", ctx.year, ctx.month)
    } else {
        "complet".to_owned()
    };
    let done = format!("igdb:{cycle}:fini");
    if ctx.db.done(&done)? {
        println!("Déjà à jour.");
        return Ok(());
    }
    if !ctx.db.done(&format!("igdb:{cycle}:noms"))? {
        save_names(ctx)?;
        ctx.db.mark(&format!("igdb:{cycle}:noms"))?;
    }
    // Mise à jour : les jeux modifiés depuis le début du cycle précédent.
    let since: i64 = ctx
        .db
        .meta("igdb_depuis")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let cycle_start: i64 = match ctx.db.meta(&format!("igdb_debut:{cycle}"))? {
        Some(v) => v.parse().unwrap_or(0),
        None => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            ctx.db
                .set_meta(&format!("igdb_debut:{cycle}"), &now.to_string())?;
            now
        }
    };
    let last_key = format!("igdb_dernier:{cycle}");
    let mut last: u64 = ctx
        .db
        .meta(&last_key)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let filter = if ctx.complete && ports_read {
        format!(" & updated_at > {since}")
    } else {
        String::new()
    };
    loop {
        time_left()?;
        let games = query(
            "games",
            &format!(
                "fields id,name,slug,alternative_names.name,first_release_date,genres,platforms,\
                 total_rating_count,cover.image_id,ports,version_parent; where id > {last}{filter}; \
                 sort id asc; limit {PAGE};"
            ),
        )?;
        let Some(max) = games.iter().filter_map(|g| g["id"].as_u64()).max() else {
            break;
        };
        let found: Vec<Item> = games.iter().flat_map(items).collect();
        ctx.db.save_step("", &found)?;
        last = max;
        ctx.db.set_meta(&last_key, &last.to_string())?;
        println!(
            "  [jeux] jusqu'au n° {last} — {} entrées en tout",
            ctx.db.count("jeux")?
        );
        if games.len() < PAGE {
            break;
        }
    }
    ctx.db.set_meta("igdb_depuis", &cycle_start.to_string())?;
    ctx.db.mark(&done)?;
    if !ports_read {
        ctx.db.mark(PORTS_STEP)?;
        println!("Jeux relus avec leurs portages.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annee_depuis_secondes() {
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(1_700_000_000), 2023);
    }
}
