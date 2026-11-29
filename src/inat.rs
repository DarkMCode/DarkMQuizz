//! Animaux (iNaturalist) : **toutes** les espèces animales observées, avec
//! leur nombre d'observations validées (« research grade ») sur chaque
//! continent (la notoriété). Sous-ensembles : classe, ordre et continent (les
//! critères du jeu).
//!
//! Limites d'iNaturalist : environ 1 demande par seconde et 10 000 par jour
//! (comptées d'un lancement à l'autre). Revu tous les trois mois.

use serde_json::json;

use crate::{db::Item, http, time_left, Ctx, Res, Stop};

const API: &str = "https://api.inaturalist.org/v1";
/// Règne animal.
const ANIMALIA: u32 = 1;
/// Continents d'iNaturalist : (numéro, nom anglais attendu).
const CONTINENTS: &[(u32, &str)] = &[
    (97392, "Africa"),
    (97395, "Asia"),
    (97391, "Europe"),
    (97394, "North America"),
    (97389, "South America"),
    (97393, "Oceania"),
];
/// L'Antarctique, si iNaturalist l'a sous ce numéro (vérifié au lancement).
const ANTARCTICA: (u32, &str) = (97390, "Antarctica");
/// Au plus 10 000 demandes par jour ; on garde une marge.
const DAILY_LIMIT: u64 = 9_000;
/// iNaturalist ne donne pas plus de 10 000 résultats par recherche.
const MAX_RESULTS: u64 = 10_000;
const PER_PAGE: u64 = 500;

/// Compte les demandes du jour (tous lancements confondus).
fn spend(ctx: &mut Ctx) -> Res {
    let (_, _, date, _) = crate::today();
    let key = format!("inat_jour:{date}");
    let used: u64 = ctx.db.meta(&key)?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if used >= DAILY_LIMIT {
        println!("  Limite du jour d'iNaturalist atteinte : la suite demain.");
        return Err(Stop::Time);
    }
    ctx.db.set_meta(&key, &(used + 1).to_string())?;
    Ok(())
}

fn get(ctx: &mut Ctx, url: &str) -> Res<serde_json::Value> {
    time_left()?;
    spend(ctx)?;
    Ok(http::get_json(url, &[])?)
}

pub fn check() -> Result<(), String> {
    let ids: Vec<String> = CONTINENTS.iter().map(|(id, _)| id.to_string()).collect();
    let json = http::get_json(&format!("{API}/places/{}", ids.join(",")), &[])?;
    let results = json["results"].as_array().cloned().unwrap_or_default();
    for (id, name) in CONTINENTS {
        let found = results
            .iter()
            .find(|p| p["id"].as_u64() == Some(u64::from(*id)))
            .and_then(|p| p["name"].as_str());
        if found != Some(*name) {
            return Err(format!(
                "iNaturalist : le lieu {id} n'est pas « {name} » ({})",
                found.unwrap_or("introuvable")
            ));
        }
    }
    Ok(())
}

fn cycle(ctx: &Ctx) -> String {
    if ctx.complete {
        format!("{}-T{}", ctx.year, (ctx.month - 1) / 3 + 1)
    } else {
        "complet".to_owned()
    }
}

/// Taxons de rang `rank` sous `parent` : (numéro, nom affiché).
fn children(ctx: &mut Ctx, parent: u32, rank: &str) -> Res<Vec<(u32, String)>> {
    let mut out = Vec::new();
    let mut page = 1u64;
    loop {
        let json = get(
            ctx,
            &format!(
                "{API}/taxa?taxon_id={parent}&rank={rank}&is_active=true&locale=fr&per_page=200&page={page}"
            ),
        )?;
        let results = json["results"].as_array().cloned().unwrap_or_default();
        for t in &results {
            if let Some(id) = t["id"].as_u64() {
                let name = t["preferred_common_name"]
                    .as_str()
                    .or_else(|| t["name"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                out.push((id as u32, name));
            }
        }
        let total = json["total_results"].as_u64().unwrap_or(0);
        if results.len() < 200 || page * 200 >= total.min(MAX_RESULTS) {
            break;
        }
        page += 1;
    }
    Ok(out)
}

/// Les ordres, avec leur classe (une fois par cycle).
fn orders(ctx: &mut Ctx, key: &str) -> Res {
    if ctx.db.done(&format!("{key}:ordres"))? {
        return Ok(());
    }
    let classes = children(ctx, ANIMALIA, "class")?;
    let mut names = Vec::new();
    let mut list = Vec::new();
    for (class, class_name) in &classes {
        names.push((format!("inat:{class}"), class_name.clone()));
        for (order, order_name) in children(ctx, *class, "order")? {
            names.push((format!("inat:{order}"), order_name));
            list.push((order, class.to_string()));
        }
    }
    println!("  Classes : {}, ordres : {}", classes.len(), list.len());
    ctx.db.save_names(&names)?;
    ctx.db.add_pending_info(key, &list)?;
    ctx.db.mark(&format!("{key}:ordres"))?;
    Ok(())
}

/// Espèces d'un taxon sur un continent ; découpé en familles puis en genres
/// si iNaturalist en a plus de 10 000.
fn species(ctx: &mut Ctx, key: &str, taxon: u32, place: u32, subset: &str, depth: usize) -> Res {
    let mut page = 1u64;
    let mut pages = 1u64;
    while page <= pages {
        let step = format!("{key}:{taxon}:{place}:{page}");
        if page > 1 && ctx.db.done(&step)? {
            page += 1;
            continue;
        }
        let json = get(
            ctx,
            &format!(
                "{API}/observations/species_counts?taxon_id={taxon}&place_id={place}\
                 &quality_grade=research&hrank=species&lrank=species&locale=fr\
                 &per_page={PER_PAGE}&page={page}"
            ),
        )?;
        let total = json["total_results"].as_u64().unwrap_or(0);
        if page == 1 && total > MAX_RESULTS {
            let rank = match depth {
                0 => "family",
                1 => "genus",
                _ => return Err(format!("iNaturalist : taxon {taxon} trop grand").into()),
            };
            for (child, _) in children(ctx, taxon, rank)? {
                species(ctx, key, child, place, subset, depth + 1)?;
            }
            return Ok(());
        }
        pages = total.div_ceil(PER_PAGE);
        let results = json["results"].as_array().cloned().unwrap_or_default();
        let items: Vec<Item> = results
            .iter()
            .filter_map(|r| {
                let t = &r["taxon"];
                let id = t["id"].as_u64()?;
                let scientific = t["name"].as_str()?;
                let name = t["preferred_common_name"].as_str().unwrap_or(scientific);
                Some(Item {
                    theme: "animaux",
                    subset: subset.to_owned(),
                    id: id.to_string(),
                    name: name.to_owned(),
                    notoriety: r["count"].as_u64().unwrap_or(0),
                    link: t["default_photo"]["medium_url"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    data: json!({ "scientifique": scientific }).to_string(),
                })
            })
            .collect();
        ctx.db.save_step(&step, &items)?;
        if results.is_empty() {
            break;
        }
        page += 1;
    }
    Ok(())
}

pub fn build(ctx: &mut Ctx) -> Res {
    let key = format!("inat:{}", cycle(ctx));
    if ctx.db.done(&format!("{key}:fini"))? {
        println!("Déjà à jour pour ce trimestre.");
        return Ok(());
    }
    orders(ctx, &key)?;
    let mut continents: Vec<u32> = CONTINENTS.iter().map(|(id, _)| *id).collect();
    let place = get(ctx, &format!("{API}/places/{}", ANTARCTICA.0))?;
    if place["results"][0]["name"].as_str() == Some(ANTARCTICA.1) {
        continents.push(ANTARCTICA.0);
    } else {
        println!(
            "  (Antarctique : pas de lieu {} sur iNaturalist)",
            ANTARCTICA.0
        );
    }
    let total = ctx.db.count_candidates(&key, false)?;
    loop {
        let batch = ctx.db.pending_info(&key, 1)?;
        let Some((order, class)) = batch.into_iter().next() else {
            break;
        };
        for place in &continents {
            let subset = format!("classe={class};ordre={order};continent={place}");
            let step = format!("{key}:{order}:{place}:fini");
            if ctx.db.done(&step)? {
                continue;
            }
            species(ctx, &key, order, *place, &subset, 0)?;
            ctx.db.mark(&step)?;
        }
        ctx.db.save_candidates(&key, &[order], &[])?;
        let pending = ctx.db.count_candidates(&key, true)?;
        println!(
            "  [animaux] {} / {total} ordres — {} entrées",
            total.saturating_sub(pending),
            ctx.db.count("animaux")?
        );
    }
    ctx.db.mark(&format!("{key}:fini"))?;
    Ok(())
}
