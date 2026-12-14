//! Thèmes tirés de Wikidata, notoriété = visites Wikipédia (toutes langues) :
//! célébrités, tableaux, monuments, races de chiens, éléments chimiques,
//! langues, marques (logos, slogans), auteurs de citations (Wikiquote).
//!
//! 1. **Repérage** : chaque élément Wikidata qui a des visites (voir
//!    `views`) est classé d'après sa nature (« est un(e) … ») ; par lots de
//!    5 000, dans les limites de Wikidata. Les éléments déjà vus sont notés
//!    (`travail/vus.bin`) : chaque nouveau mois, seuls les nouveaux sont
//!    repérés.
//! 2. **Fiches** : les candidats de chaque thème, par lots (nom, critères,
//!    réponses, dates, lien de l'image…).
//! 3. **Notoriété** : quand les visites changent, elle est mise à jour pour
//!    tous les éléments (sans rien redemander).

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Write},
    path::PathBuf,
};

use serde_json::json;

use crate::{
    db::Item,
    geo::{commons, views_of},
    time_left, views,
    wd::{self, Field, Kind, Record},
    Ctx, Res, Stop,
};

/// Domaines des célébrités (les mêmes que le jeu) : métiers racines Wikidata,
/// sous-métiers compris.
const DOMAINS: &[(&str, &[u32])] = &[
    ("cinema", &[33999, 2526255, 28389, 947873, 245068, 3282637]),
    ("music", &[639669, 177220, 36834, 2252262, 130857]),
    ("sport", &[2066131, 50995749]),
    ("politics", &[82955, 193391]),
    ("science", &[901, 170790, 205375, 81096, 39631]),
    ("literature", &[36180, 49757, 4964182, 1930187]),
    (
        "arts",
        &[1028181, 1281618, 42973, 33231, 3391743, 3501317, 715301],
    ),
    ("history", &[116, 47064, 189290, 11900058, 3242115]),
];
const OTHER_DOMAIN: &str = "other";

/// Époques (année de naissance), les mêmes que le jeu.
const PERIODS: &[(&str, i32, i32)] = &[
    ("antiquity", i32::MIN, 499),
    ("middle-ages", 500, 1499),
    ("1500", 1500, 1799),
    ("1800", 1800, 1899),
    ("1900", 1900, 1949),
    ("1950", 1950, 1979),
    ("1980", 1980, i32::MAX),
];

/// Types de monuments (noms anglais Wikidata ; sous-types compris).
const MONUMENT_TYPES: &[&str] = &[
    "religious building",
    "castle",
    "palace",
    "tower",
    "bridge",
    "museum",
    "monument",
    "skyscraper",
    "fortification",
    "stadium",
    "archaeological site",
    "statue",
    "lighthouse",
    "dam",
    "memorial",
    "triumphal arch",
    "mausoleum",
    "fountain",
];

const HUMAN: u32 = 5;
const PAINTING: u32 = 3_305_213;
const DOG_BREED: u32 = 39_367;
const DOG: u32 = 144;
const ELEMENT: u32 = 11_344;
const LANGUAGE: u32 = 34_770;
const LANGUAGE_FAMILY: u32 = 25_295;
const BRAND: u32 = 431_289;
const COMPANY: u32 = 783_794;

/// Thèmes dont la notoriété vient des visites (identifiant « Q… »).
pub const WIKI_THEMES: &[&str] = &[
    "pays",
    "regions_fr",
    "etats_us",
    "celebrites",
    "tableaux",
    "monuments",
    "chiens",
    "elements",
    "langues",
    "marques",
    "citations",
];

/// Thèmes repérés par leur nature.
const SWEPT: &[&str] = &[
    "celebrites",
    "tableaux",
    "monuments",
    "chiens",
    "elements",
    "langues",
    "marques",
];

/// Lot du repérage.
const SWEEP_BATCH: usize = 2000;

/// Les classes de chaque thème, et ce qu'il faut pour les fiches.
struct Classes {
    /// Classe → thèmes repérés.
    by_class: HashMap<u32, Vec<&'static str>>,
    /// Types de monuments : (type, ses classes).
    monument_types: Vec<(u32, HashSet<u32>)>,
    elements: HashSet<u32>,
    brands: HashSet<u32>,
    /// Métier → domaines.
    occupations: HashMap<u32, Vec<&'static str>>,
}

/// Classes déjà connues (`travail/classes.json`) : chaque famille est
/// demandée à Wikidata une seule fois, enregistrée aussitôt, puis gardée.
/// Seules les familles qui manquent sont demandées.
pub struct ClassCache {
    sets: HashMap<u32, Vec<u32>>,
    names: HashMap<String, u32>,
}

impl ClassCache {
    fn path() -> PathBuf {
        PathBuf::from("travail").join("classes.json")
    }

    pub fn load() -> Self {
        let empty = ClassCache {
            sets: HashMap::new(),
            names: HashMap::new(),
        };
        let Ok(text) = std::fs::read_to_string(Self::path()) else {
            return empty;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            return empty;
        };
        let sets = json["familles"]
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| {
                        let q = k.parse().ok()?;
                        let list = v
                            .as_array()?
                            .iter()
                            .filter_map(|c| c.as_u64().map(|c| c as u32))
                            .collect();
                        Some((q, list))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let names = json["noms"]
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_u64()? as u32)))
                    .collect()
            })
            .unwrap_or_default();
        ClassCache { sets, names }
    }

    fn save(&self) -> Result<(), String> {
        let json = json!({ "familles": self.sets, "noms": self.names });
        std::fs::create_dir_all("travail").map_err(|e| format!("travail : {e}"))?;
        std::fs::write(Self::path(), json.to_string())
            .map_err(|e| format!("{} : {e}", Self::path().display()))
    }

    /// La classe et toutes ses sous-classes (demandées une seule fois).
    pub fn closure(&mut self, root: u32) -> Result<HashSet<u32>, String> {
        if let Some(list) = self.sets.get(&root) {
            return Ok(list.iter().copied().collect());
        }
        let set = wd::closure(root)?;
        self.sets.insert(root, set.iter().copied().collect());
        self.save()?;
        Ok(set)
    }

    /// Les types de monuments, par nom anglais (cherchés une seule fois).
    fn monument_names(&mut self) -> Result<HashMap<String, u32>, String> {
        if !MONUMENT_TYPES.iter().all(|n| self.names.contains_key(*n)) {
            self.names = wd::by_english_name(MONUMENT_TYPES, "?i wdt:P279 [] .")?;
            self.save()?;
        }
        Ok(self.names.clone())
    }
}

fn classes() -> Result<Classes, String> {
    let mut cache = ClassCache::load();
    if cache.sets.is_empty() {
        println!("Classes de chaque thème (première fois)…");
    } else {
        println!("Classes de chaque thème : déjà connues.");
    }
    let mut by_class: HashMap<u32, Vec<&'static str>> = HashMap::new();
    let mut add = |theme: &'static str, set: &HashSet<u32>| {
        for c in set {
            let themes = by_class.entry(*c).or_default();
            if !themes.contains(&theme) {
                themes.push(theme);
            }
        }
    };
    add("celebrites", &HashSet::from([HUMAN]));
    add("tableaux", &cache.closure(PAINTING)?);
    add("chiens", &cache.closure(DOG_BREED)?);
    let elements = cache.closure(ELEMENT)?;
    add("elements", &elements);
    add("langues", &cache.closure(LANGUAGE)?);
    let brand_classes = cache.closure(BRAND)?;
    let mut brands = brand_classes.clone();
    brands.extend(cache.closure(COMPANY)?);
    add("marques", &brands);
    let names = cache.monument_names()?;
    let mut monument_types = Vec::new();
    for name in MONUMENT_TYPES {
        let q = names[*name];
        let set = cache.closure(q)?;
        add("monuments", &set);
        monument_types.push((q, set));
    }
    let mut occupations: HashMap<u32, Vec<&'static str>> = HashMap::new();
    for (domain, roots) in DOMAINS {
        for root in *roots {
            for o in cache.closure(*root)? {
                let list = occupations.entry(o).or_default();
                if !list.contains(domain) {
                    list.push(domain);
                }
            }
        }
    }
    Ok(Classes {
        by_class,
        monument_types,
        elements,
        brands: brand_classes,
        occupations,
    })
}

fn seen_path() -> PathBuf {
    PathBuf::from("travail").join("vus.bin")
}

fn load_seen() -> Result<Vec<u8>, String> {
    let path = seen_path();
    let mut bytes = Vec::new();
    if path.exists() {
        File::open(&path)
            .and_then(|mut f| f.read_to_end(&mut bytes))
            .map_err(|e| format!("{} : {e}", path.display()))?;
    }
    Ok(bytes)
}

fn save_seen(bits: &[u8]) -> Result<(), String> {
    let path = seen_path();
    let tmp = path.with_extension("tmp");
    File::create(&tmp)
        .and_then(|mut f| f.write_all(bits))
        .map_err(|e| format!("{} : {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{} : {e}", path.display()))
}

fn is_seen(bits: &[u8], q: usize) -> bool {
    bits.get(q / 8).is_some_and(|b| b & (1 << (q % 8)) != 0)
}

fn set_seen(bits: &mut Vec<u8>, q: usize) {
    if q / 8 >= bits.len() {
        bits.resize(q / 8 + 1, 0);
    }
    bits[q / 8] |= 1 << (q % 8);
}

/// 1. Repérage des nouveaux éléments visités.
fn sweep(ctx: &mut Ctx, classes: &Classes, views: &[u32]) -> Res {
    let mut seen = load_seen()?;
    let todo: Vec<u32> = (1..views.len())
        .filter(|q| views[*q] > 0 && !is_seen(&seen, *q))
        .map(|q| q as u32)
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    println!(
        "Repérage : {} éléments à classer (lots de {SWEEP_BATCH})",
        todo.len()
    );
    let field = [Field {
        name: "c",
        path: "wdt:P31",
        kind: Kind::All,
    }];
    let batches = todo.len().div_ceil(SWEEP_BATCH);
    let mut found: HashMap<&'static str, Vec<u32>> = HashMap::new();
    for (i, batch) in todo.chunks(SWEEP_BATCH).enumerate() {
        time_left()?;
        for r in wd::fetch(batch, &field)? {
            for c in r.qids("c") {
                for theme in classes.by_class.get(&c).into_iter().flatten() {
                    found.entry(theme).or_default().push(r.qid);
                }
            }
        }
        for q in batch {
            set_seen(&mut seen, *q as usize);
        }
        if (i + 1) % 10 == 0 || i + 1 == batches {
            for (theme, list) in found.drain() {
                ctx.db.add_candidates(theme, &list)?;
            }
            save_seen(&seen)?;
            println!(
                "  Repérage : lot {}/{batches} — {}",
                i + 1,
                SWEPT
                    .iter()
                    .map(|t| format!("{t} {}", ctx.db.count_candidates(t, false).unwrap_or(0)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    Ok(())
}

fn period(year: Option<i32>) -> &'static str {
    match year {
        Some(y) => PERIODS
            .iter()
            .find(|(_, from, to)| (*from..=*to).contains(&y))
            .map(|(id, _, _)| *id)
            .unwrap_or("unknown"),
        None => "unknown",
    }
}

fn century(year: Option<i32>) -> String {
    match year {
        Some(y) if y > 0 => ((y - 1) / 100 + 1).to_string(),
        Some(_) => "avant-jc".to_owned(),
        None => "inconnu".to_owned(),
    }
}

fn domains(classes: &Classes, occupations: &[u32]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for o in occupations {
        for d in classes.occupations.get(o).into_iter().flatten() {
            if !out.contains(d) {
                out.push(d);
            }
        }
    }
    if out.is_empty() {
        out.push(OTHER_DOMAIN);
    }
    out
}

/// Noms des valeurs de critères : ceux déjà connus, sinon demandés (et
/// enregistrés pour le jeu).
struct Names {
    known: HashMap<String, String>,
}

impl Names {
    fn get(&mut self, ctx: &mut Ctx, qids: &[u32]) -> Result<(), String> {
        let missing: Vec<u32> = qids
            .iter()
            .copied()
            .filter(|q| !self.known.contains_key(&format!("Q{q}")))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let found = wd::labels(&missing)?;
        let pairs: Vec<(String, String)> = found
            .into_iter()
            .map(|(q, n)| (format!("Q{q}"), n))
            .collect();
        ctx.db.save_names(&pairs)?;
        self.known.extend(pairs);
        Ok(())
    }
    fn of(&self, q: u32) -> String {
        self.known
            .get(&format!("Q{q}"))
            .cloned()
            .unwrap_or_default()
    }
}

fn person_fields(aliases: bool) -> Vec<Field> {
    let mut f = vec![
        Field {
            name: "n",
            path: "",
            kind: Kind::Label,
        },
        Field {
            name: "occ",
            path: "wdt:P106",
            kind: Kind::All,
        },
        Field {
            name: "b",
            path: "wdt:P569",
            kind: Kind::Year,
        },
        Field {
            name: "d",
            path: "wdt:P570",
            kind: Kind::Year,
        },
        Field {
            name: "sex",
            path: "wdt:P21",
            kind: Kind::One,
        },
        Field {
            name: "img",
            path: "wdt:P18",
            kind: Kind::One,
        },
    ];
    if aliases {
        f.push(Field {
            name: "a",
            path: "",
            kind: Kind::Aliases,
        });
    }
    f
}

/// Lots des fiches, selon le poids des fiches.
fn batch_size(theme: &str) -> usize {
    match theme {
        "celebrites" => 400,
        "langues" => 50,
        _ => 200,
    }
}

fn fields_of(theme: &str) -> Vec<Field> {
    match theme {
        "celebrites" => person_fields(false),
        "tableaux" => vec![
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
                name: "by",
                path: "wdt:P170",
                kind: Kind::All,
            },
            Field {
                name: "y",
                path: "wdt:P571",
                kind: Kind::Year,
            },
            Field {
                name: "mv",
                path: "wdt:P135",
                kind: Kind::All,
            },
            Field {
                name: "img",
                path: "wdt:P18",
                kind: Kind::One,
            },
        ],
        "monuments" => vec![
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
                name: "cls",
                path: "wdt:P31",
                kind: Kind::All,
            },
            Field {
                name: "country",
                path: "wdt:P17",
                kind: Kind::One,
            },
            Field {
                name: "img",
                path: "wdt:P18",
                kind: Kind::One,
            },
            Field {
                name: "coord",
                path: "wdt:P625",
                kind: Kind::One,
            },
        ],
        "chiens" => vec![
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
                name: "sup",
                path: "wdt:P279",
                kind: Kind::All,
            },
            Field {
                name: "img",
                path: "wdt:P18",
                kind: Kind::One,
            },
        ],
        "elements" => vec![
            Field {
                name: "n",
                path: "",
                kind: Kind::Label,
            },
            Field {
                name: "sym",
                path: "wdt:P246",
                kind: Kind::One,
            },
            Field {
                name: "z",
                path: "wdt:P1086",
                kind: Kind::One,
            },
            Field {
                name: "cls",
                path: "wdt:P31",
                kind: Kind::All,
            },
            Field {
                name: "sup",
                path: "wdt:P279",
                kind: Kind::All,
            },
        ],
        "langues" => vec![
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
                name: "iso1",
                path: "wdt:P218",
                kind: Kind::One,
            },
            Field {
                name: "iso3",
                path: "wdt:P220",
                kind: Kind::One,
            },
            Field {
                name: "anc",
                // Familles directes seulement : les chemins (« wdt:P279+ »…)
                // sont calculés par Wikidata sur toute la base avant d'être
                // appliqués à la fiche, et dépassent son temps même pour une
                // seule langue. L'outil remonte lui-même l'arbre (`climb`).
                path: "wdt:P279",
                kind: Kind::All,
            },
            Field {
                name: "cont",
                // Lieux d'origine ; leurs continents sont cherchés ensuite
                // (même raison que pour les familles).
                path: "wdt:P2341",
                kind: Kind::All,
            },
        ],
        "marques" => vec![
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
                name: "cls",
                path: "wdt:P31",
                kind: Kind::All,
            },
            Field {
                name: "sec",
                path: "wdt:P452",
                kind: Kind::All,
            },
            Field {
                name: "logo",
                path: "wdt:P154",
                kind: Kind::One,
            },
            Field {
                name: "slogan",
                path: "wdt:P1451",
                kind: Kind::Langs,
            },
            Field {
                name: "y",
                path: "wdt:P571",
                kind: Kind::Year,
            },
        ],
        _ => Vec::new(),
    }
}

/// Familles de langues : (famille, ses familles parentes).
fn language_families() -> Result<HashMap<u32, Vec<u32>>, String> {
    let rows = wd::query_all(
        &format!(
            "SELECT ?f ?g WHERE {{ ?f wdt:P31 wd:Q{LANGUAGE_FAMILY} . \
             OPTIONAL {{ ?f wdt:P279 ?g . ?g wdt:P31 wd:Q{LANGUAGE_FAMILY} . }} }}"
        ),
        "familles de langues",
    )?;
    let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
    for r in rows {
        let Some(f) = r.get("f").and_then(|v| wd::qid(v)) else {
            continue;
        };
        let parents = out.entry(f).or_default();
        if let Some(g) = r.get("g").and_then(|v| wd::qid(v)) {
            parents.push(g);
        }
    }
    Ok(out)
}

/// Contexte des fiches.
struct Detail<'a> {
    classes: &'a Classes,
    views: &'a [u32],
    /// Pays (Q-id) → sous-ensemble géographique.
    countries: HashMap<u32, String>,
    families: HashMap<u32, Vec<u32>>,
}

/// Les entrées (une par plus petit sous-ensemble) d'une fiche, et les
/// valeurs de critères dont il faut le nom.
fn items_of(theme: &'static str, r: &Record, d: &Detail, names: &Names) -> (Vec<Item>, Vec<u32>) {
    let name = r.label("n");
    if name.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let id = format!("Q{}", r.qid);
    let notoriety = views_of(d.views, r.qid);
    let mut refs = Vec::new();
    let (subsets, link, data): (Vec<String>, String, serde_json::Value) = match theme {
        "celebrites" => {
            let birth = r.year("b");
            let occ = r.qids("occ");
            let subsets = domains(d.classes, &occ)
                .into_iter()
                .map(|dom| format!("domaine={dom};epoque={}", period(birth)))
                .collect();
            let data = json!({
                "naissance": birth,
                "deces": r.year("d"),
                "sexe": r.get("sex").rsplit('/').next(),
                "metiers": occ,
            });
            (subsets, commons(r.get("img")), data)
        }
        "tableaux" => {
            let year = r.year("y");
            let mv = r.qids("mv");
            let by = r.qids("by");
            refs.extend(&mv);
            refs.extend(&by);
            let mut subsets: Vec<String> = mv
                .iter()
                .map(|m| format!("siecle={};mouvement=Q{m}", century(year)))
                .collect();
            if subsets.is_empty() {
                subsets.push(format!("siecle={};mouvement=aucun", century(year)));
            }
            let data = json!({
                "autres_noms": r.list("a"),
                "annee": year,
                "auteurs_q": by,
                "auteurs": by.iter().map(|q| names.of(*q)).collect::<Vec<_>>(),
            });
            (subsets, commons(r.get("img")), data)
        }
        "monuments" => {
            let cls: HashSet<u32> = r.qids("cls").into_iter().collect();
            let country = wd::qid(r.get("country"));
            let place = country
                .and_then(|c| d.countries.get(&c).cloned())
                .unwrap_or_else(|| "continent=autre;sous-region=autre".to_owned());
            let mut subsets = Vec::new();
            for (t, set) in &d.classes.monument_types {
                if cls.iter().any(|c| set.contains(c)) {
                    refs.push(*t);
                    subsets.push(format!("{place};type=Q{t}"));
                }
            }
            let data = json!({
                "autres_noms": r.list("a"),
                "pays": country.map(|c| format!("Q{c}")),
                "coordonnees": r.get("coord"),
            });
            (subsets, commons(r.get("img")), data)
        }
        "chiens" => {
            let groups: Vec<u32> = r
                .qids("sup")
                .into_iter()
                .filter(|g| *g != DOG && *g != DOG_BREED)
                .collect();
            refs.extend(&groups);
            let mut subsets: Vec<String> = groups.iter().map(|g| format!("groupe=Q{g}")).collect();
            if subsets.is_empty() {
                subsets.push("groupe=aucun".to_owned());
            }
            let data = json!({ "autres_noms": r.list("a") });
            (subsets, commons(r.get("img")), data)
        }
        "elements" => {
            let mut families: Vec<u32> = r
                .qids("cls")
                .into_iter()
                .chain(r.qids("sup"))
                .filter(|c| *c != ELEMENT && d.classes.elements.contains(c))
                .collect();
            families.sort_unstable();
            families.dedup();
            refs.extend(&families);
            let mut subsets: Vec<String> =
                families.iter().map(|f| format!("famille=Q{f}")).collect();
            if subsets.is_empty() {
                subsets.push("famille=aucune".to_owned());
            }
            let data = json!({
                "symbole": r.get("sym"),
                "numero": r.get("z").parse::<u32>().ok(),
            });
            (subsets, String::new(), data)
        }
        "langues" => {
            let anc: HashSet<u32> = r.qids("anc").into_iter().collect();
            // Familles les plus hautes (sans famille parente).
            let mut top: Vec<u32> = anc
                .iter()
                .copied()
                .filter(|a| {
                    d.families
                        .get(a)
                        .is_some_and(|parents| parents.iter().all(|p| !d.families.contains_key(p)))
                })
                .collect();
            top.sort_unstable();
            let mut continents = r.qids("cont");
            continents.sort_unstable();
            continents.dedup();
            refs.extend(&top);
            refs.extend(&continents);
            let fams: Vec<String> = if top.is_empty() {
                vec!["aucune".to_owned()]
            } else {
                top.iter().map(|f| format!("Q{f}")).collect()
            };
            let conts: Vec<String> = if continents.is_empty() {
                vec!["inconnu".to_owned()]
            } else {
                continents.iter().map(|c| format!("Q{c}")).collect()
            };
            let subsets = fams
                .iter()
                .flat_map(|f| {
                    conts
                        .iter()
                        .map(move |c| format!("famille={f};continent={c}"))
                })
                .collect();
            let data = json!({
                "autres_noms": r.list("a"),
                "iso1": r.get("iso1"),
                "iso3": r.get("iso3"),
            });
            (subsets, String::new(), data)
        }
        "marques" => {
            let is_brand = r.qids("cls").iter().any(|c| d.classes.brands.contains(c));
            let logo = commons(r.get("logo"));
            // Slogans rangés par langue : le jeu prend ceux de sa langue.
            let slogans = r.by_lang("slogan");
            // Les entreprises (pas des marques) : seulement avec un logo ou un
            // slogan, sinon rien à demander.
            if !is_brand && logo.is_empty() && slogans.is_empty() {
                return (Vec::new(), Vec::new());
            }
            let sectors = r.qids("sec");
            refs.extend(&sectors);
            let mut subsets: Vec<String> =
                sectors.iter().map(|s| format!("secteur=Q{s}")).collect();
            if subsets.is_empty() {
                subsets.push("secteur=aucun".to_owned());
            }
            let data = json!({
                "autres_noms": r.list("a"),
                "slogans": slogans,
                "creation": r.year("y"),
            });
            (subsets, logo, data)
        }
        _ => return (Vec::new(), Vec::new()),
    };
    let data = data.to_string();
    let items = subsets
        .into_iter()
        .map(|subset| Item {
            theme,
            subset,
            id: id.clone(),
            name: name.clone(),
            notoriety,
            link: link.clone(),
            data: data.clone(),
        })
        .collect();
    (items, refs)
}

/// Une propriété, un seul pas, pour des éléments donnés : élément → valeurs.
/// Une demande refusée comme trop longue est coupée en deux ; un seul
/// élément refusé est signalé et compté sans valeur, sans arrêter le thème.
fn one_step(items: &[u32], property: &str) -> Result<HashMap<u32, Vec<u32>>, String> {
    let mut out: HashMap<u32, Vec<u32>> = items.iter().map(|q| (*q, Vec::new())).collect();
    let mut stack: Vec<&[u32]> = items.chunks(200).collect();
    while let Some(part) = stack.pop() {
        let values: Vec<String> = part.iter().map(|q| format!("wd:Q{q}")).collect();
        let sparql = format!(
            "SELECT ?c ?p WHERE {{ VALUES ?c {{ {} }} ?c wdt:{property} ?p }}",
            values.join(" ")
        );
        match wd::query(&sparql)? {
            Some(rows) => {
                for r in rows {
                    if let (Some(c), Some(p)) = (
                        r.get("c").and_then(|v| wd::qid(v)),
                        r.get("p").and_then(|v| wd::qid(v)),
                    ) {
                        out.entry(c).or_default().push(p);
                    }
                }
            }
            None if part.len() > 1 => {
                let (a, b) = part.split_at(part.len() / 2);
                stack.push(a);
                stack.push(b);
            }
            None => {
                let e = format!(
                    "Wikidata : {property} de Q{} trop long à lire ({})",
                    part[0],
                    wd::last_refusal()
                );
                println!("  ERREUR : {e}");
                crate::log(&e);
            }
        }
    }
    Ok(out)
}

/// Langues : remplace les familles directes par toutes les familles
/// au-dessus (8 étages au plus), et les lieux d'origine par leurs
/// continents. Chaque famille n'est demandée qu'une fois (`parents`).
fn climb(records: &mut [wd::Record], parents: &mut HashMap<u32, Vec<u32>>) -> Result<(), String> {
    const LEVELS: usize = 8;
    let entity = |q: &u32| format!("http://www.wikidata.org/entity/Q{q}");
    // Continents de tous les lieux d'origine du lot, en une fois.
    let places: Vec<u32> = records
        .iter()
        .flat_map(|r| r.qids("cont"))
        .collect::<HashSet<u32>>()
        .into_iter()
        .collect();
    let continents_of = one_step(&places, "P30")?;
    for r in records.iter_mut() {
        let mut all: HashSet<u32> = HashSet::new();
        let mut level: Vec<u32> = r.qids("anc");
        for _ in 0..LEVELS {
            let fresh: Vec<u32> = level.iter().copied().filter(|q| all.insert(*q)).collect();
            if fresh.is_empty() {
                break;
            }
            let unknown: Vec<u32> = fresh
                .iter()
                .copied()
                .filter(|q| !parents.contains_key(q))
                .collect();
            if !unknown.is_empty() {
                parents.extend(one_step(&unknown, "P279")?);
            }
            level = fresh
                .iter()
                .flat_map(|q| parents.get(q).cloned().unwrap_or_default())
                .collect();
        }
        let anc: Vec<String> = all.iter().map(entity).collect();
        r.fields.insert("anc".to_owned(), anc.join("|"));
        let continents: HashSet<u32> = r
            .qids("cont")
            .iter()
            .flat_map(|p| continents_of.get(p).cloned().unwrap_or_default())
            .collect();
        let cont: Vec<String> = continents.iter().map(entity).collect();
        r.fields.insert("cont".to_owned(), cont.join("|"));
    }
    Ok(())
}

/// 2. Les fiches des candidats d'un thème.
fn details(ctx: &mut Ctx, theme: &'static str, d: &Detail, names: &mut Names) -> Res {
    // Rien n'est laissé : les fiches que Wikidata n'a pas pu envoyer au
    // lancement précédent sont redemandées.
    ctx.db.retry_candidates(theme)?;
    let total = ctx.db.count_candidates(theme, false)?;
    let pending = ctx.db.count_candidates(theme, true)?;
    if pending == 0 {
        println!("Fiches : {theme} — déjà à jour ({total} fiches)");
        return Ok(());
    }
    println!(
        "Fiches : {theme} — {} / {total} déjà faites, {pending} à faire",
        total - pending
    );
    let fields = fields_of(theme);
    let size = batch_size(theme);
    let mut batches = 0u64;
    // Langues : familles au-dessus de chaque famille déjà demandées.
    let mut parents: HashMap<u32, Vec<u32>> = HashMap::new();
    loop {
        time_left()?;
        let batch = ctx.db.pending_candidates(theme, size)?;
        if batch.is_empty() {
            break;
        }
        let mut records = wd::fetch(&batch, &fields)?;
        if theme == "langues" {
            climb(&mut records, &mut parents)?;
        }
        // D'abord les noms des critères (pour les données des fiches).
        let mut refs = Vec::new();
        for r in &records {
            if theme == "tableaux" {
                refs.extend(r.qids("by"));
            }
        }
        names.get(ctx, &refs)?;
        let mut items = Vec::new();
        let mut refs = Vec::new();
        for r in &records {
            let (mut found, more) = items_of(theme, r, d, names);
            items.append(&mut found);
            refs.extend(more);
        }
        names.get(ctx, &refs)?;
        ctx.db.save_candidates(theme, &batch, &items)?;
        // Seules les fiches que Wikidata n'a pas pu lire (erreur signalée)
        // sont à refaire au lancement suivant. Une fiche absente d'une
        // réponse complète n'a rien à donner (supprimée, fusionnée ou sans
        // ces données) : elle est faite, sans élément.
        let unreadable: HashSet<u32> = wd::take_unreadable().into_iter().collect();
        let failed: Vec<u32> = batch
            .iter()
            .copied()
            .filter(|q| unreadable.contains(q))
            .collect();
        ctx.db.skip_candidates(theme, &failed)?;
        batches += 1;
        // Une ligne toutes les 2 000 fiches environ.
        if batches % (2000 / size as u64).max(1) == 1 {
            let pending = ctx.db.count_candidates(theme, true)?;
            println!(
                "  {theme} : {} / {total} fiches lues",
                total.saturating_sub(pending)
            );
        }
    }
    Ok(())
}

/// Auteurs de citations : les personnes qui ont une page sur Wikiquote en
/// français (revu chaque mois).
fn quotes(ctx: &mut Ctx, d: &Detail) -> Res {
    let step = format!("citations:{}-{:02}", ctx.year, ctx.month);
    if ctx.db.done(&step)? {
        return Ok(());
    }
    let rows = wd::query_all(
        "SELECT ?q ?t WHERE { ?a schema:about ?q ; schema:isPartOf <https://fr.wikiquote.org/> ; \
         schema:name ?t . ?q wdt:P31 wd:Q5 . }",
        "auteurs Wikiquote",
    )?;
    let titles: HashMap<u32, String> = rows
        .iter()
        .filter_map(|r| Some((wd::qid(r.get("q")?)?, r.get("t")?.clone())))
        .collect();
    let mut qids: Vec<u32> = titles.keys().copied().collect();
    qids.sort_unstable();
    println!("Auteurs Wikiquote : {}", qids.len());
    let fields = person_fields(false);
    let mut items = Vec::new();
    for chunk in qids.chunks(400) {
        time_left()?;
        for r in wd::fetch(chunk, &fields)? {
            let name = r.label("n");
            if name.is_empty() {
                continue;
            }
            let birth = r.year("b");
            let data = json!({
                "wikiquote": titles.get(&r.qid),
                "naissance": birth,
                "deces": r.year("d"),
            })
            .to_string();
            for dom in domains(d.classes, &r.qids("occ")) {
                items.push(Item {
                    theme: "citations",
                    subset: format!("domaine={dom};siecle={}", century(birth)),
                    id: format!("Q{}", r.qid),
                    name: name.clone(),
                    notoriety: views_of(d.views, r.qid),
                    link: commons(r.get("img")),
                    data: data.clone(),
                });
            }
        }
    }
    ctx.db.save_step(&step, &items)?;
    Ok(())
}

/// 3. Notoriété de tous les éléments, d'après les visites.
fn refresh(ctx: &mut Ctx, views: &[u32]) -> Res {
    if ctx.db.meta("vues_modifiees")?.as_deref() != Some("1") {
        return Ok(());
    }
    println!("Mise à jour de la notoriété (nouvelles visites)…");
    for theme in WIKI_THEMES {
        let values: Vec<(String, u64)> = ctx
            .db
            .ids(theme)?
            .into_iter()
            .filter_map(|id| {
                let q = id.strip_prefix('Q')?.parse::<u32>().ok()?;
                Some((id, views_of(views, q)))
            })
            .collect();
        ctx.db.set_notoriety(theme, &values)?;
    }
    // Pokémon et appellations : refaits avec les nouvelles visites.
    ctx.db.forget("pokemon:")?;
    ctx.db.forget("aop:")?;
    ctx.db.set_meta("vues_modifiees", "0")?;
    Ok(())
}

/// Une seule fois : les slogans des marques déjà dans la base sont relus
/// avec leur langue (avant, seul le texte était gardé). Rien d'autre n'est
/// redemandé.
fn slogan_languages_once(ctx: &mut Ctx) -> Res {
    const STEP: &str = "marques:slogans-langues";
    if ctx.db.done(STEP)? {
        return Ok(());
    }
    let err = |e: rusqlite::Error| e.to_string();
    let rows: Vec<(String, String)> = {
        let conn = ctx.db.conn();
        let mut stmt = conn
            .prepare("SELECT id, MIN(data) FROM items WHERE theme = 'marques' GROUP BY id")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)?
    };
    let qids: Vec<u32> = rows
        .iter()
        .filter_map(|(id, _)| id.strip_prefix('Q')?.parse().ok())
        .collect();
    let field = [Field {
        name: "slogan",
        path: "wdt:P1451",
        kind: Kind::Langs,
    }];
    let mut slogans: HashMap<u32, std::collections::BTreeMap<String, Vec<String>>> = HashMap::new();
    for chunk in qids.chunks(2000) {
        time_left()?;
        for r in wd::fetch(chunk, &field)? {
            slogans.insert(r.qid, r.by_lang("slogan"));
        }
    }
    let mut values: Vec<(String, String)> = Vec::new();
    let mut with_french = 0usize;
    for (id, data) in rows {
        let Some(qid) = id.strip_prefix('Q').and_then(|q| q.parse::<u32>().ok()) else {
            continue;
        };
        let mut value: serde_json::Value =
            serde_json::from_str(&data).unwrap_or(serde_json::Value::Null);
        let Some(fields) = value.as_object_mut() else {
            continue;
        };
        let by_lang = slogans.remove(&qid).unwrap_or_default();
        if by_lang.contains_key("fr") {
            with_french += 1;
        }
        fields.insert("slogans".to_owned(), json!(by_lang));
        values.push((id, value.to_string()));
    }
    let count = ctx.db.set_data("marques", &values)?;
    println!(
        "Slogans avec leur langue : {count} fiches de marques complétées ({with_french} marques avec un slogan en français)."
    );
    ctx.db.mark(STEP)?;
    Ok(())
}

/// Une seule fois : famille et zone de chaque langue d'après Glottolog
/// (classification de référence, par code ISO 639-3), à la place de celles
/// tirées de Wikidata (familles en double, continents manquants). Les
/// sous-ensembles deviennent « famille=<glottocode>;continent=<zone> » ;
/// noms des familles : clés « glottolog:<glottocode> ».
fn language_families_once(ctx: &mut Ctx) -> Res {
    const STEP: &str = "langues:glottolog";
    const URL: &str =
        "https://raw.githubusercontent.com/glottolog/glottolog-cldf/master/cldf/languages.csv";
    if ctx.db.done(STEP)? {
        return Ok(());
    }
    let bytes = crate::http::request("GET", URL, &[], crate::http::Body::Empty, true)
        .map_err(|f| f.text(URL))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let col = |name: &str| header.iter().position(|h| h.trim() == name);
    let (Some(c_id), Some(c_name), Some(c_area), Some(c_iso), Some(c_family)) = (
        col("ID"),
        col("Name"),
        col("Macroarea"),
        col("ISO639P3code"),
        col("Family_ID"),
    ) else {
        return Err(Stop::Fail(format!(
            "Glottolog : colonnes inattendues ({})",
            header.join(",")
        )));
    };
    let mut names: HashMap<String, String> = HashMap::new();
    let mut by_iso: HashMap<String, (String, String)> = HashMap::new();
    for line in lines {
        let f = split_csv(line);
        let get = |i: usize| f.get(i).map(|s| s.trim()).unwrap_or_default();
        let id = get(c_id);
        names.insert(id.to_owned(), get(c_name).to_owned());
        let iso = get(c_iso);
        if iso.is_empty() {
            continue;
        }
        // Langue isolée : sa propre famille.
        let family = if get(c_family).is_empty() {
            id
        } else {
            get(c_family)
        };
        // Plusieurs zones (« Africa;Eurasia;… ») : l'Eurasie d'abord, sinon la 1re.
        let areas: Vec<&str> = get(c_area).split(';').map(str::trim).collect();
        let area = if areas.contains(&"Eurasia") {
            "Eurasia"
        } else {
            areas[0]
        };
        let area = area.to_lowercase().replace(' ', "-");
        let area = if area.is_empty() {
            "inconnu".to_owned()
        } else {
            area
        };
        by_iso.insert(iso.to_owned(), (family.to_owned(), area));
    }
    let rows: Vec<(String, String, i64, String, String)> = {
        let err = |e: rusqlite::Error| e.to_string();
        let conn = ctx.db.conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, MIN(name), MAX(notoriety), MIN(link), MIN(data) FROM items \
                 WHERE theme = 'langues' GROUP BY id",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)?
    };
    let mut items = Vec::new();
    let mut family_names: Vec<(String, String)> = Vec::new();
    let mut matched = 0usize;
    for (id, name, notoriety, link, data) in rows {
        let value: serde_json::Value =
            serde_json::from_str(&data).unwrap_or(serde_json::Value::Null);
        // Macrolangues (« ara », « zho »…) : absentes de Glottolog, on prend
        // leur langue principale.
        let found = value["iso3"]
            .as_str()
            .map(|iso| {
                MACROLANGUAGES
                    .iter()
                    .find(|(m, _)| *m == iso)
                    .map_or(iso, |(_, main)| *main)
            })
            .and_then(|iso| by_iso.get(iso));
        let subset = match found {
            Some((family, area)) => {
                matched += 1;
                if let Some(n) = names.get(family) {
                    family_names.push((format!("glottolog:{family}"), n.clone()));
                }
                format!("famille={family};continent={area}")
            }
            None => "famille=aucune;continent=inconnu".to_owned(),
        };
        items.push(Item {
            theme: "langues",
            subset,
            id,
            name,
            notoriety: notoriety.max(0) as u64,
            link,
            data,
        });
    }
    family_names.sort();
    family_names.dedup();
    ctx.db.save_names(&family_names)?;
    println!(
        "Glottolog : {matched} langues sur {} avec leur famille et leur zone",
        items.len()
    );
    ctx.db.replace_theme("langues", STEP, &items)?;
    Ok(())
}

/// Macrolangue ISO 639-3 → sa langue principale (code présent dans Glottolog).
const MACROLANGUAGES: &[(&str, &str)] = &[
    ("ara", "arb"),
    ("iku", "ike"),
    ("kon", "kng"),
    ("orm", "gaz"),
    ("oji", "ojg"),
    ("srd", "src"),
    ("grn", "gug"),
    ("kau", "knc"),
    ("que", "quz"),
    ("swa", "swh"),
    ("zho", "cmn"),
    ("mlg", "plt"),
    ("yid", "ydd"),
    ("est", "ekk"),
    ("fas", "pes"),
    ("msa", "zsm"),
    ("aze", "azj"),
];

/// Champs d'une ligne CSV (virgules ; guillemets doubles).
fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut field)),
            c => field.push(c),
        }
    }
    out.push(field);
    out
}

/// Marques cherchées au plus (les plus connues d'abord), et nombre de
/// logos sonores trouvés qui suffit.
const SOUND_LOGO_BRANDS: usize = 5000;
const SOUND_LOGO_WANTED: usize = 500;
/// Mots qui désignent un logo sonore dans le titre d'une vidéo.
const SOUND_LOGO_WORDS: &[&str] = &[
    "logo sonore",
    "identite sonore",
    "signature sonore",
    "jingle",
    "sound logo",
    "sonic logo",
    "audio logo",
    "musical logo",
];
/// Mots qui écartent une vidéo (compilations, versions modifiées…).
const SOUND_LOGO_EXCLUDED: &[&str] = &[
    "remix",
    "compilation",
    "top",
    "evolution",
    "history",
    "histoire",
    "parodie",
    "parody",
    "earrape",
    "reversed",
    "effects",
    "sponsored by",
    "variations",
    "slowed",
    "extended",
];

/// Texte comparable : minuscules sans accents, mots séparés par une espace,
/// une espace au début et à la fin.
fn plain_words(text: &str) -> String {
    let mut out = String::from(" ");
    for c in text.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            c => c,
        };
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// Texte encodé pour une adresse.
fn url_encoded(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// La vidéo est-elle le logo sonore de cette marque ?
fn sound_logo_ok(title: &str, brand: &str) -> bool {
    let t = plain_words(title);
    let b = plain_words(brand);
    b.trim().len() > 1
        && t.contains(&b)
        && SOUND_LOGO_WORDS
            .iter()
            .any(|w| t.contains(&format!(" {w} ")))
        && !SOUND_LOGO_EXCLUDED
            .iter()
            .any(|w| t.contains(&format!(" {w} ")))
}

/// Logos sonores des marques, de la plus connue à la moins connue, jusqu'à
/// en avoir trouvé `SOUND_LOGO_WANTED` (au plus `SOUND_LOGO_BRANDS` marques
/// cherchées) : une recherche YouTube par marque (clé `YOUTUBE_API_KEY` des secrets GitHub), vidéos gardées dans
/// la fiche (« logos_sonores »). Environ 100 recherches par jour (quota de
/// la clé) : l'étape reprend au lancement suivant là où elle s'est arrêtée.
fn sound_logos(ctx: &mut Ctx) -> Res {
    const STEP: &str = "marques:logos-sonores";
    if ctx.db.done(STEP)? {
        return Ok(());
    }
    // Quota du jour déjà atteint à un lancement précédent : rien avant demain
    // (sinon chaque demande refusée attend plusieurs minutes).
    let (_, _, date, _) = crate::today();
    if ctx.db.meta("logos_sonores_quota")?.as_deref() == Some(date.as_str()) {
        println!("Logos sonores : quota YouTube du jour déjà atteint, la suite demain.");
        return Ok(());
    }
    let key = std::env::var("YOUTUBE_API_KEY").unwrap_or_default();
    if key.is_empty() {
        println!("Logos sonores : clé YouTube absente (secret YOUTUBE_API_KEY), étape remise à plus tard.");
        return Ok(());
    }
    let brands: Vec<(String, String, String)> = {
        let err = |e: rusqlite::Error| e.to_string();
        let conn = ctx.db.conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, MIN(name), MIN(data) FROM items WHERE theme = 'marques' \
                 GROUP BY id ORDER BY MAX(notoriety) DESC LIMIT ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([SOUND_LOGO_BRANDS as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)?
    };
    let (mut searched, mut found) = (0usize, 0usize);
    // Logos déjà trouvés aux lancements précédents.
    let mut total = brands
        .iter()
        .filter(|(_, _, data)| data.contains("\"logos_sonores\""))
        .count();
    for (id, name, data) in brands {
        if total >= SOUND_LOGO_WANTED {
            break;
        }
        let done = format!("logo-sonore:{id}");
        if ctx.db.done(&done)? {
            continue;
        }
        time_left()?;
        let query = format!(
            "{name} logo sonore|identité sonore|signature sonore|jingle|sound logo|sonic logo|audio logo"
        );
        let url = format!(
            "https://www.googleapis.com/youtube/v3/search?part=snippet&type=video\
             &videoEmbeddable=true&maxResults=15&q={}&key={key}",
            url_encoded(&query)
        );
        let json = match crate::http::request("GET", &url, &[], crate::http::Body::Empty, false) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .map_err(|e| format!("YouTube : réponse illisible ({e})"))?,
            // Quota du jour épuisé (403 ou 429) : la suite au prochain lancement.
            Err(crate::http::Fail::Status(403 | 429, _)) => {
                ctx.db.set_meta("logos_sonores_quota", &date)?;
                println!("Logos sonores : quota YouTube du jour atteint ({searched} marques cherchées, {found} trouvées) ; la suite au prochain lancement.");
                return Ok(());
            }
            // Autre erreur : notée, et la suite au prochain lancement (sans
            // arrêter les autres thèmes).
            Err(f) => {
                let e = format!("Logos sonores : {}", f.text(&url));
                println!("  ERREUR : {e}");
                crate::log(&e);
                return Ok(());
            }
        };
        searched += 1;
        let videos: Vec<String> = json["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| {
                sound_logo_ok(
                    &v["snippet"]["title"]
                        .as_str()
                        .unwrap_or_default()
                        .replace("&#39;", "'")
                        .replace("&amp;", "&"),
                    &name,
                )
            })
            .filter_map(|v| v["id"]["videoId"].as_str().map(str::to_owned))
            .collect();
        if !videos.is_empty() {
            found += 1;
            total += 1;
            let mut value: serde_json::Value =
                serde_json::from_str(&data).unwrap_or(serde_json::Value::Null);
            if let Some(fields) = value.as_object_mut() {
                fields.insert("logos_sonores".to_owned(), json!(videos));
                ctx.db
                    .set_data("marques", &[(id.clone(), value.to_string())])?;
            }
        }
        ctx.db.mark(&done)?;
    }
    println!(
        "Logos sonores : fini ({total} marques avec un logo sonore ; {searched} cherchées à ce lancement, {found} trouvées)."
    );
    ctx.db.mark(STEP)?;
    Ok(())
}

pub fn build(ctx: &mut Ctx) -> Res {
    slogan_languages_once(ctx)?;
    language_families_once(ctx)?;
    let views = views::load()?;
    if views.is_empty() {
        // Rien d'anormal : les visites se calculent d'abord ; ce thème suit.
        println!("En attente des visites Wikipédia (premiers lancements).");
        return Err(Stop::Time);
    }
    refresh(ctx, &views)?;
    let classes = classes()?;
    sweep(ctx, &classes, &views)?;
    let countries: HashMap<u32, String> = ctx
        .db
        .subsets("pays")?
        .into_iter()
        .filter_map(|(id, subset)| Some((id.strip_prefix('Q')?.parse().ok()?, subset)))
        .collect();
    let families = language_families()?;
    let detail = Detail {
        classes: &classes,
        views: &views,
        countries,
        families,
    };
    let mut names = Names {
        known: ctx.db.all_names()?,
    };
    // Noms des valeurs fixes (domaines et époques : traduits par le jeu).
    let fixed: Vec<u32> = classes.monument_types.iter().map(|(t, _)| *t).collect();
    names.get(ctx, &fixed)?;
    for theme in SWEPT {
        details(ctx, theme, &detail, &mut names)?;
    }
    quotes(ctx, &detail)?;
    // En dernier : ne retarde ni n'arrête les autres thèmes.
    sound_logos(ctx)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logos_sonores_gardes_ou_ecartes() {
        assert!(sound_logo_ok("SNCF - Logo sonore (2005)", "SNCF"));
        assert!(sound_logo_ok("Intel Sound Logo", "Intel"));
        assert!(sound_logo_ok(
            "Identité sonore Société Générale",
            "Société générale"
        ));
        assert!(!sound_logo_ok("Intel logo", "Intel"));
        assert!(!sound_logo_ok("Netflix sound logo remix", "Netflix"));
        assert!(!sound_logo_ok("Top 10 jingles SNCF", "SNCF"));
        assert!(!sound_logo_ok("Jingle Bells", "SNCF"));
    }

    #[test]
    fn epoques_et_siecles() {
        assert_eq!(period(Some(1969)), "1950");
        assert_eq!(period(Some(-300)), "antiquity");
        assert_eq!(period(None), "unknown");
        assert_eq!(century(Some(1900)), "19");
        assert_eq!(century(Some(1901)), "20");
        assert_eq!(century(Some(-50)), "avant-jc");
    }

    #[test]
    fn bits_vus() {
        let mut bits = Vec::new();
        set_seen(&mut bits, 42);
        assert!(is_seen(&bits, 42));
        assert!(!is_seen(&bits, 41));
        assert!(!is_seen(&bits, 4_000));
    }
}
