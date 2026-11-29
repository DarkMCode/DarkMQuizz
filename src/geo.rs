//! Pays, régions françaises et États américains (Wikidata). Notoriété : les
//! visites Wikipédia (mises à jour par `wikidata` quand elles changent).
//! Revus chaque mois (capitales, populations… peuvent changer).

use std::collections::HashMap;

use serde_json::json;

use crate::{
    db::Item,
    views,
    wd::{self, Field, Kind},
    Ctx, Res,
};

/// Sous-régions des pays (les mêmes que le jeu) : continent, sous-région, codes.
const REGIONS: &[(&str, &str, &str)] = &[
    ("africa", "north", "dz eg ly ma sd tn"),
    (
        "africa",
        "east",
        "bi km dj er et ke mg mw mu mz rw sc so ss ug tz zm zw",
    ),
    ("africa", "middle", "ao cm cf td cg cd gq ga st"),
    ("africa", "south", "bw sz ls na za"),
    (
        "africa",
        "west",
        "bj bf cv ci gm gh gn gw lr ml mr ne ng sn sl tg",
    ),
    (
        "americas",
        "caribbean",
        "ag bs bb cu dm do gd ht jm kn lc vc tt",
    ),
    ("americas", "central", "bz cr sv gt hn mx ni pa"),
    ("americas", "south", "ar bo br cl co ec gy py pe sr uy ve"),
    ("americas", "north", "ca us"),
    ("asia", "central", "kz kg tj tm uz"),
    ("asia", "east", "cn jp kp kr mn"),
    ("asia", "southeast", "bn kh id la my mm ph sg th tl vn"),
    ("asia", "south", "af bd bt in ir mv np pk lk"),
    (
        "asia",
        "west",
        "am az bh cy ge iq il jo kw lb om qa sa sy tr ae ye",
    ),
    ("europe", "east", "by bg cz hu pl md ro ru sk ua"),
    ("europe", "north", "dk ee fi is ie lv lt no se gb"),
    (
        "europe",
        "south",
        "al ad ba hr gr it mt me mk pt sm rs si es",
    ),
    ("europe", "west", "at be fr de li lu mc nl ch"),
    ("oceania", "australia", "au nz"),
    ("oceania", "melanesia", "fj pg sb vu"),
    ("oceania", "micronesia", "ki mh fm nr pw"),
    ("oceania", "polynesia", "ws to tv"),
];

/// Grandes régions du Census américain, par code postal.
const US_AREAS: &str = "CT:northeast ME:northeast MA:northeast NH:northeast RI:northeast \
VT:northeast NJ:northeast NY:northeast PA:northeast IL:midwest IN:midwest MI:midwest \
OH:midwest WI:midwest IA:midwest KS:midwest MN:midwest MO:midwest NE:midwest ND:midwest \
SD:midwest DE:south FL:south GA:south MD:south NC:south SC:south VA:south WV:south \
AL:south KY:south MS:south TN:south AR:south LA:south OK:south TX:south AZ:west CO:west \
ID:west MT:west NV:west NM:west UT:west WY:west AK:west CA:west HI:west OR:west WA:west";

/// Codes INSEE des 18 régions actuelles (les mêmes que le jeu).
const FR_REGIONS: &str = "84 27 53 24 94 44 32 11 28 75 76 52 93 01 02 03 04 06";

/// Sous-ensemble d'un pays d'après son code ISO.
pub fn country_subset(code: &str) -> String {
    let code = code.to_lowercase();
    for (continent, sub, codes) in REGIONS {
        if codes.split(' ').any(|c| c == code) {
            return format!("continent={continent};sous-region={sub}");
        }
    }
    "continent=autre;sous-region=autre".to_owned()
}

/// Visites d'un élément.
pub fn views_of(views: &[u32], q: u32) -> u64 {
    views.get(q as usize).copied().map(u64::from).unwrap_or(0)
}

/// Fichier Wikimedia Commons : seulement son nom (le jeu refait l'adresse
/// « https://commons.wikimedia.org/wiki/Special:FilePath/<nom> »).
pub fn commons(url: &str) -> String {
    url.rsplit_once("/Special:FilePath/")
        .map(|(_, name)| name.to_owned())
        .unwrap_or_else(|| url.to_owned())
}

fn ids_of(rows: &[wd::Row]) -> Vec<u32> {
    let mut ids: Vec<u32> = rows
        .iter()
        .filter_map(|r| r.get("q").and_then(|v| wd::qid(v)))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn names(labels: &HashMap<u32, String>, qids: &[u32]) -> Vec<String> {
    qids.iter().filter_map(|q| labels.get(q).cloned()).collect()
}

fn countries(views: &[u32]) -> Result<Vec<Item>, String> {
    let rows = wd::query_all(
        "SELECT DISTINCT ?q WHERE { { ?q wdt:P31 wd:Q3624078 } UNION { ?q wdt:P463 wd:Q1065 } \
         ?q wdt:P297 [] . FILTER NOT EXISTS { ?q wdt:P576 [] } }",
        "pays",
    )?;
    let fields = [
        Field {
            name: "n",
            path: "",
            kind: Kind::Label,
        },
        Field {
            name: "a",
            path: "",
            kind: Kind::Aliases,
        },
        Field {
            name: "iso2",
            path: "wdt:P297",
            kind: Kind::One,
        },
        Field {
            name: "iso3",
            path: "wdt:P298",
            kind: Kind::One,
        },
        Field {
            name: "cap",
            path: "P36",
            kind: Kind::Current,
        },
        Field {
            name: "lang",
            path: "P37",
            kind: Kind::Current,
        },
        Field {
            name: "cur",
            path: "P38",
            kind: Kind::Current,
        },
        Field {
            name: "pop",
            path: "wdt:P1082",
            kind: Kind::One,
        },
        Field {
            name: "flag",
            path: "wdt:P41",
            kind: Kind::One,
        },
        Field {
            name: "anthem",
            path: "wdt:P85",
            kind: Kind::One,
        },
        Field {
            name: "audio",
            path: "wdt:P85/wdt:P51",
            kind: Kind::One,
        },
    ];
    let mut records = Vec::new();
    for chunk in ids_of(&rows).chunks(40) {
        records.extend(wd::fetch(chunk, &fields)?);
    }
    let mut refs: Vec<u32> = records
        .iter()
        .flat_map(|r| [r.qids("cap"), r.qids("lang"), r.qids("cur")].concat())
        .collect();
    refs.sort_unstable();
    refs.dedup();
    let labels = wd::labels(&refs)?;
    Ok(records
        .iter()
        .filter_map(|r| {
            let name = r.label("n");
            let code = r.get("iso2").to_lowercase();
            if name.is_empty() || code.is_empty() {
                return None;
            }
            let data = json!({
                "code": code,
                "iso3": r.get("iso3").to_lowercase(),
                "autres_noms": r.list("a"),
                "capitales": names(&labels, &r.qids("cap")),
                "langues": names(&labels, &r.qids("lang")),
                "monnaies": names(&labels, &r.qids("cur")),
                "population": r.get("pop").parse::<f64>().ok().map(|p| p as u64),
                "hymne": r.get("anthem").rsplit('/').next(),
                "hymne_son": commons(r.get("audio")),
            });
            Some(Item {
                theme: "pays",
                subset: country_subset(&code),
                id: format!("Q{}", r.qid),
                name,
                notoriety: views_of(views, r.qid),
                link: commons(r.get("flag")),
                data: data.to_string(),
            })
        })
        .collect())
}

/// Régions ou États : `list_query` donne chaque élément (`?q`) et son code
/// (`?c`) ; `subset` accepte un code (et donne le sous-ensemble) ou le refuse.
/// Un seul élément par code (le plus visité). Renvoie aussi les codes de
/// `expected` qui manquent.
fn simple_places(
    views: &[u32],
    theme: &'static str,
    list_query: &str,
    expected: &[&str],
    subset: impl Fn(&str) -> Option<String>,
) -> Result<(Vec<Item>, Vec<String>), String> {
    let rows = wd::query_all(list_query, theme)?;
    // Élément → son code accepté (un élément peut en avoir plusieurs).
    // Élément → (code accepté, nom), d'après la liste elle-même : un élément
    // de la liste n'est jamais perdu, même si sa fiche ne revient pas.
    let mut codes: HashMap<u32, (String, String)> = HashMap::new();
    for r in &rows {
        if let (Some(q), Some(c)) = (r.get("q").and_then(|v| wd::qid(v)), r.get("c")) {
            if subset(c).is_some() {
                let name = r
                    .get("l")
                    .filter(|l| !l.is_empty())
                    .or_else(|| r.get("le"))
                    .cloned()
                    .unwrap_or_default();
                let entry = codes.entry(q).or_insert((c.clone(), String::new()));
                entry.0 = c.clone();
                if entry.1.is_empty() {
                    entry.1 = name;
                }
            }
        }
    }
    let fields = [
        Field {
            name: "a",
            path: "",
            kind: Kind::Aliases,
        },
        Field {
            name: "cap",
            path: "P36",
            kind: Kind::Current,
        },
        Field {
            name: "pop",
            path: "wdt:P1082",
            kind: Kind::One,
        },
    ];
    let mut ids: Vec<u32> = codes.keys().copied().collect();
    // Un seul élément par code (le plus visité).
    ids.sort_by_key(|q| (std::cmp::Reverse(views_of(views, *q)), *q));
    let mut seen = std::collections::HashSet::new();
    ids.retain(|q| seen.insert(codes[q].0.clone()));
    let missing: Vec<String> = expected
        .iter()
        .filter(|c| !seen.contains(**c))
        .map(|c| c.to_string())
        .collect();
    let records: HashMap<u32, wd::Record> = wd::fetch(&ids, &fields)?
        .into_iter()
        .map(|r| (r.qid, r))
        .collect();
    let refs: Vec<u32> = records.values().flat_map(|r| r.qids("cap")).collect();
    let labels = wd::labels(&refs)?;
    let items = ids
        .iter()
        .filter_map(|q| {
            let (code, name) = &codes[q];
            let r = records.get(q);
            let data = json!({
                "code": code,
                "autres_noms": r.map(|r| r.list("a")).unwrap_or_default(),
                "chefs_lieux": r.map(|r| names(&labels, &r.qids("cap"))).unwrap_or_default(),
                "population": r.and_then(|r| r.get("pop").parse::<f64>().ok()).map(|p| p as u64),
            });
            Some(Item {
                theme,
                subset: subset(code)?,
                id: format!("Q{q}"),
                name: if name.is_empty() {
                    code.clone()
                } else {
                    name.clone()
                },
                notoriety: views_of(views, *q),
                link: String::new(),
                data: data.to_string(),
            })
        })
        .collect();
    Ok((items, missing))
}

pub fn build(ctx: &mut Ctx) -> Res {
    let step = format!("geo3:{}-{:02}", ctx.year, ctx.month);
    if ctx.db.done(&step)? {
        println!("Déjà à jour ce mois-ci.");
        return Ok(());
    }
    let views = views::load()?;
    let pays = countries(&views)?;
    println!("Pays : {}", pays.len());
    let fr_codes: Vec<&str> = FR_REGIONS.split(' ').collect();
    let (regions, missing_fr) = simple_places(
        &views,
        "regions_fr",
        "SELECT ?q ?c ?l ?le WHERE { ?q wdt:P2585 ?c . FILTER NOT EXISTS { ?q wdt:P576 [] } \
         OPTIONAL { ?q rdfs:label ?l . FILTER(LANG(?l) = \"fr\") } \
         OPTIONAL { ?q rdfs:label ?le . FILTER(LANG(?le) = \"en\") } }",
        &fr_codes,
        |code| fr_codes.contains(&code).then(|| "toutes".to_owned()),
    )?;
    println!("Régions françaises : {}", regions.len());
    let us_codes: Vec<String> = US_AREAS
        .split_whitespace()
        .filter_map(|e| e.split(':').next())
        .map(|p| format!("US-{p}"))
        .collect();
    let us_refs: Vec<&str> = us_codes.iter().map(String::as_str).collect();
    let (states, missing_us) = simple_places(
        &views,
        "etats_us",
        "SELECT ?q ?c ?l ?le WHERE { ?q wdt:P300 ?c . FILTER(STRSTARTS(?c, \"US-\")) \
         FILTER NOT EXISTS { ?q wdt:P576 [] } \
         OPTIONAL { ?q rdfs:label ?l . FILTER(LANG(?l) = \"fr\") } \
         OPTIONAL { ?q rdfs:label ?le . FILTER(LANG(?le) = \"en\") } }",
        &us_refs,
        |code| {
            let postal = code.strip_prefix("US-")?;
            US_AREAS
                .split_whitespace()
                .find_map(|e| e.strip_prefix(postal)?.strip_prefix(':'))
                .map(|area| format!("region={area}"))
        },
    )?;
    println!("États américains : {}", states.len());
    let missing: Vec<String> = missing_fr.into_iter().chain(missing_us).collect();
    let all: Vec<Item> = pays.into_iter().chain(regions).chain(states).collect();
    if !missing.is_empty() {
        // Enregistré quand même, mais refait au lancement suivant.
        ctx.db.save_step("", &all)?;
        return Err(format!("Wikidata : codes introuvables : {}", missing.join(", ")).into());
    }
    ctx.db.save_step(&step, &all)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sous_regions() {
        assert_eq!(country_subset("FR"), "continent=europe;sous-region=west");
        assert_eq!(country_subset("xk"), "continent=autre;sous-region=autre");
        assert_eq!(US_AREAS.split_whitespace().count(), 50);
    }
}
