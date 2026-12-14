//! Demandes à Wikidata (service SPARQL), dans les limites du site : au plus
//! 45 s de calcul par minute (voir `http`), demandes par lots, et un lot trop
//! long est coupé en deux plutôt que redemandé tel quel.

use std::collections::{HashMap, HashSet};

use crate::http::{self, Body, Fail};

/// Le nouveau service de recherche Wikidata (SPARQL standard).
const ENDPOINT: &str = "https://query.wikidata.org/sparql";
const ENTITY: &str = "http://www.wikidata.org/entity/Q";

pub type Row = HashMap<String, String>;

/// Préfixes déclarés dans chaque demande : l'ancien service Wikidata les
/// connaît d'office, le nouveau (SPARQL standard) non.
const PREFIXES: &str = "PREFIX wd: <http://www.wikidata.org/entity/>
PREFIX wdt: <http://www.wikidata.org/prop/direct/>
PREFIX p: <http://www.wikidata.org/prop/>
PREFIX ps: <http://www.wikidata.org/prop/statement/>
PREFIX pq: <http://www.wikidata.org/prop/qualifier/>
PREFIX wikibase: <http://wikiba.se/ontology#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX schema: <http://schema.org/>
PREFIX hint: <http://www.bigdata.com/queryHints#>
";

/// Résultat d'une demande : `None` si elle a pris trop de temps (à découper).
/// Réponse exacte de Wikidata au dernier refus (pour les messages d'erreur).
static LAST_REFUSAL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// La réponse exacte de Wikidata au dernier refus.
pub fn last_refusal() -> String {
    LAST_REFUSAL.lock().map(|s| s.clone()).unwrap_or_default()
}

fn refused(reason: String) {
    if let Ok(mut last) = LAST_REFUSAL.lock() {
        *last = reason.chars().take(300).collect();
    }
}

pub fn query(sparql: &str) -> Result<Option<Vec<Row>>, String> {
    let full = format!("{PREFIXES}{sparql}");
    let form = [("query", full.as_str()), ("format", "json")];
    let bytes = match http::request(
        "POST",
        ENDPOINT,
        &[("Accept", "application/sparql-results+json")],
        Body::Form(&form),
        false,
    ) {
        Ok(b) => b,
        // Calcul trop long (limite de temps par demande) : à découper.
        // Demande trop grosse pour le service (413) ou calcul abandonné par
        // le service (504 « backend_timeout ») : à découper aussi.
        Err(Fail::Status(code, msg))
            if code == 500
                || code == 413
                || (code == 504 && msg.contains("backend_timeout"))
                || too_long(&msg) =>
        {
            refused(format!("erreur {code} : {}", http::one_line(&msg)));
            return Ok(None);
        }
        Err(f) => return Err(f.text(ENDPOINT)),
    };
    let json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(j) => j,
        // Une réponse coupée (temps dépassé au milieu de l'envoi).
        Err(e) => {
            refused(format!("réponse coupée ({e})"));
            return Ok(None);
        }
    };
    let rows = json["results"]["bindings"]
        .as_array()
        .ok_or("Wikidata : réponse inattendue")?
        .iter()
        .map(|b| {
            b.as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v["value"].as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    Ok(Some(rows))
}

/// Le message dit-il que la demande a pris trop de temps ?
fn too_long(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("timeout") || m.contains("timed out") || m.contains("time limit")
}

/// Une demande qui doit aboutir (petite liste) : trop longue = erreur.
pub fn query_all(sparql: &str, what: &str) -> Result<Vec<Row>, String> {
    query(sparql)
        .map_err(|e| format!("{e} ({what})"))?
        .ok_or_else(|| format!("Wikidata : demande trop longue ({what})"))
}

/// « http://www.wikidata.org/entity/Q42 » → 42.
pub fn qid(value: &str) -> Option<u32> {
    value.strip_prefix(ENTITY)?.parse().ok()
}

pub fn values(qids: &[u32]) -> String {
    let mut out = String::with_capacity(qids.len() * 11);
    for q in qids {
        out.push_str("wd:Q");
        out.push_str(&q.to_string());
        out.push(' ');
    }
    out
}

/// Vérification de départ.
pub fn check() -> Result<(), String> {
    let rows = query_all(
        "SELECT ?c WHERE { wd:Q42 wdt:P31 ?c } LIMIT 1",
        "vérification",
    )?;
    if rows.is_empty() {
        Err("Wikidata : réponse vide".into())
    } else {
        Ok(())
    }
}

/// La classe et toutes ses sous-classes.
pub fn closure(root: u32) -> Result<HashSet<u32>, String> {
    // Niveau par niveau (les sous-classes directes d'un paquet de classes à
    // la fois) : chaque demande reste petite, même pour les très grandes
    // familles de classes (« entreprise »…), que le service refuse en une
    // seule demande.
    const PARENTS: usize = 200;
    let mut set: HashSet<u32> = HashSet::from([root]);
    let mut level: Vec<u32> = vec![root];
    while !level.is_empty() {
        let mut next = Vec::new();
        for chunk in level.chunks(PARENTS) {
            for c in subclasses(chunk, root)? {
                if set.insert(c) {
                    next.push(c);
                }
            }
        }
        level = next;
    }
    Ok(set)
}

/// Sous-classes directes d'un paquet de classes. Un paquet refusé (trop
/// long, trop gros, réponse coupée) est coupé en deux, jusqu'à une seule
/// classe ; une seule classe refusée est redemandée après une attente (le
/// service peut être surchargé un moment), puis c'est une erreur.
fn subclasses(parents: &[u32], root: u32) -> Result<Vec<u32>, String> {
    const TRIES: u64 = 4;
    let values: Vec<String> = parents.iter().map(|q| format!("wd:Q{q}")).collect();
    let sparql = format!(
        "SELECT ?c WHERE {{ VALUES ?p {{ {} }} ?c wdt:P279 ?p }}",
        values.join(" ")
    );
    for attempt in 1..=TRIES {
        let rows = query(&sparql).map_err(|e| format!("{e} (sous-classes de Q{root})"))?;
        if let Some(rows) = rows {
            return Ok(rows.iter().filter_map(|r| qid(r.get("c")?)).collect());
        }
        if parents.len() > 1 {
            let (a, b) = parents.split_at(parents.len() / 2);
            let mut out = subclasses(a, root)?;
            out.extend(subclasses(b, root)?);
            return Ok(out);
        }
        if attempt < TRIES {
            let wait = 30 * attempt;
            println!(
                "  [Wikidata] sous-classes de Q{} refusées : nouvel essai dans {wait} s",
                parents[0]
            );
            std::thread::sleep(std::time::Duration::from_secs(wait));
        }
    }
    Err(format!(
        "Wikidata : demande trop longue (sous-classes de Q{}, famille de Q{root})",
        parents[0]
    ))
}

/// Trouve des éléments par leur nom anglais exact (ex. « rock music ») ;
/// en cas d'homonymes, le plus présent dans les Wikipédias. `extra` :
/// condition en plus sur `?i` (ex. « ?i wdt:P31 wd:Q188451 . »).
pub fn by_english_name(names: &[&str], extra: &str) -> Result<HashMap<String, u32>, String> {
    let list: Vec<String> = names
        .iter()
        .map(|n| format!("\"{}\"@en", n.replace('"', "\\\"")))
        .collect();
    // Un nom par demande : plusieurs noms ensemble dépassent le temps permis
    // par le serveur de Wikidata, un seul nom est immédiat.
    let mut rows = Vec::new();
    for (name, literal) in names.iter().zip(&list) {
        rows.extend(query_all(
            &format!(
                // Ordre imposé (« optimizer None ») : chercher d'abord le nom
                // dans l'index, puis lire le nombre de sites de ces seuls
                // éléments. Sans ça, le serveur parcourt d'abord les sites de
                // tous les éléments de Wikidata et dépasse son temps.
                "SELECT ?n ?i ?s ?k WHERE {{ hint:Query hint:optimizer \"None\" . \
                 BIND({literal} AS ?n) \
                 {{ ?i rdfs:label {literal} . BIND(1 AS ?k) }} UNION {{ ?i skos:altLabel {literal} . BIND(0 AS ?k) }} \
                 {extra} ?i wikibase:sitelinks ?s . }}"
            ),
            &format!("nom anglais « {name} »"),
        )?);
    }
    // Nom principal d'abord, sinon un autre nom ; puis le plus présent.
    let mut best: HashMap<String, (u32, (u8, u64))> = HashMap::new();
    for r in &rows {
        let (Some(n), Some(i), Some(s)) = (
            r.get("n"),
            r.get("i").and_then(|v| qid(v)),
            r.get("s").and_then(|v| v.parse::<u64>().ok()),
        ) else {
            continue;
        };
        let rank = (u8::from(r.get("k").map(String::as_str) == Some("1")), s);
        let e = best.entry(n.clone()).or_insert((i, rank));
        if rank > e.1 {
            *e = (i, rank);
        }
    }
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !best.contains_key(*n))
        .collect();
    if !missing.is_empty() {
        return Err(format!("Wikidata : introuvable : {}", missing.join(", ")));
    }
    Ok(best.into_iter().map(|(n, (i, _))| (n, i)).collect())
}

/// Une valeur à lire pour chaque élément.
pub struct Field {
    pub name: &'static str,
    /// Le chemin depuis `?q` (ex. « wdt:P106 »). Vide pour les noms.
    pub path: &'static str,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Toutes les valeurs, séparées par « | ».
    All,
    /// Une valeur au hasard.
    One,
    /// La plus petite année.
    Year,
    /// Le nom en français (sinon en anglais).
    Label,
    /// Les autres noms en français.
    Aliases,
    /// Toutes les valeurs actuelles de la propriété `path` (ex. « P36 ») :
    /// ni dépréciées, ni terminées (date de fin).
    Current,
    /// Tous les textes avec leur langue (« fr:texte »), séparés par « | ».
    Langs,
}

fn field_query(qids: &[u32], fields: &[Field]) -> String {
    let mut select = String::from("?q");
    let mut body = String::new();
    for f in fields {
        let v = format!("?v_{}", f.name);
        match f.kind {
            Kind::All => {
                select.push_str(&format!(
                    " (GROUP_CONCAT(DISTINCT STR({v}); separator=\"|\") AS ?{})",
                    f.name
                ));
                body.push_str(&format!("OPTIONAL {{ ?q {} {v} . }}\n", f.path));
            }
            Kind::One => {
                select.push_str(&format!(" (SAMPLE(STR({v})) AS ?{})", f.name));
                body.push_str(&format!("OPTIONAL {{ ?q {} {v} . }}\n", f.path));
            }
            Kind::Year => {
                select.push_str(&format!(" (MIN(YEAR({v})) AS ?{})", f.name));
                body.push_str(&format!("OPTIONAL {{ ?q {} {v} . }}\n", f.path));
            }
            Kind::Label => {
                select.push_str(&format!(
                    " (SAMPLE(?fr_{n}) AS ?{n}) (SAMPLE(?en_{n}) AS ?{n}_en)",
                    n = f.name
                ));
                body.push_str(&format!(
                    "OPTIONAL {{ ?q rdfs:label ?fr_{n} . FILTER(LANG(?fr_{n}) = \"fr\") }}\n\
                     OPTIONAL {{ ?q rdfs:label ?en_{n} . FILTER(LANG(?en_{n}) = \"en\") }}\n",
                    n = f.name
                ));
            }
            Kind::Aliases => {
                select.push_str(&format!(
                    " (GROUP_CONCAT(DISTINCT STR({v}); separator=\"|\") AS ?{})",
                    f.name
                ));
                body.push_str(&format!(
                    "OPTIONAL {{ ?q skos:altLabel {v} . FILTER(LANG({v}) = \"fr\") }}\n"
                ));
            }
            Kind::Langs => {
                select.push_str(&format!(
                    " (GROUP_CONCAT(DISTINCT CONCAT(LANG({v}), \":\", STR({v})); separator=\"|\") AS ?{})",
                    f.name
                ));
                body.push_str(&format!("OPTIONAL {{ ?q {} {v} . }}\n", f.path));
            }
            Kind::Current => {
                select.push_str(&format!(
                    " (GROUP_CONCAT(DISTINCT STR({v}); separator=\"|\") AS ?{})",
                    f.name
                ));
                body.push_str(&format!(
                    "OPTIONAL {{ ?q p:{p} ?s_{n} . ?s_{n} ps:{p} {v} . \
                     FILTER NOT EXISTS {{ ?s_{n} pq:P582 [] }} \
                     FILTER NOT EXISTS {{ ?s_{n} wikibase:rank wikibase:DeprecatedRank }} }}\n",
                    p = f.path,
                    n = f.name
                ));
            }
        }
    }
    format!(
        "SELECT {select} WHERE {{\nVALUES ?q {{ {} }}\n{body}}} GROUP BY ?q",
        values(qids)
    )
}

/// Une fiche lue : chaque champ et ses valeurs.
pub struct Record {
    pub qid: u32,
    pub fields: HashMap<String, String>,
}

impl Record {
    /// Valeur brute d'un champ (vide si absent).
    pub fn get(&self, name: &str) -> &str {
        self.fields.get(name).map(String::as_str).unwrap_or("")
    }
    /// Toutes les valeurs d'un champ « All ».
    pub fn list(&self, name: &str) -> Vec<&str> {
        self.get(name)
            .split('|')
            .filter(|s| !s.is_empty())
            .collect()
    }
    /// Les textes d'un champ « Langs », rangés par langue (« fr » → textes).
    pub fn by_lang(&self, name: &str) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for value in self.list(name) {
            if let Some((lang, text)) = value.split_once(':') {
                let text = text.trim();
                if !lang.is_empty() && !text.is_empty() {
                    out.entry(lang.to_owned())
                        .or_default()
                        .push(text.to_owned());
                }
            }
        }
        out
    }
    /// Les valeurs « Q… » d'un champ, en numéros.
    pub fn qids(&self, name: &str) -> Vec<u32> {
        self.list(name).into_iter().filter_map(qid).collect()
    }
    /// Nom en français, sinon en anglais.
    pub fn label(&self, name: &str) -> String {
        let fr = self.get(name);
        if fr.is_empty() {
            self.get(&format!("{name}_en")).to_owned()
        } else {
            fr.to_owned()
        }
    }
    pub fn year(&self, name: &str) -> Option<i32> {
        self.get(name).parse().ok()
    }
}

/// Lit les champs d'une liste d'éléments, par lots (coupés en deux s'ils
/// prennent trop de temps).
/// Fiches que Wikidata n'a pas pu lire pendant ce lancement (à redemander).
static UNREADABLE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Les fiches illisibles notées depuis le dernier appel (et les oublie).
pub fn take_unreadable() -> Vec<u32> {
    UNREADABLE
        .lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default()
}

pub fn fetch(qids: &[u32], fields: &[Field]) -> Result<Vec<Record>, String> {
    // Un champ par demande : plusieurs champs à valeurs multiples dans une
    // même demande se multiplient entre eux (30 noms × 15 familles × 3
    // continents = 1 350 lignes pour une seule fiche) et dépassent le temps
    // permis par Wikidata. Séparés, chacun reste petit.
    let mut merged: HashMap<u32, Record> = HashMap::new();
    let mut order: Vec<u32> = Vec::new();
    for field in fields {
        for r in fetch_fields(qids, std::slice::from_ref(field))? {
            match merged.get_mut(&r.qid) {
                Some(known) => known.fields.extend(r.fields),
                None => {
                    order.push(r.qid);
                    merged.insert(r.qid, r);
                }
            }
        }
    }
    Ok(order
        .into_iter()
        .filter_map(|q| merged.remove(&q))
        .collect())
}

/// Les champs donnés, pour ces fiches, en une demande (coupée en deux tant
/// que Wikidata ne peut pas la lire d'un coup).
fn fetch_fields(qids: &[u32], fields: &[Field]) -> Result<Vec<Record>, String> {
    let mut out = Vec::with_capacity(qids.len());
    let mut stack: Vec<&[u32]> = vec![qids];
    while let Some(part) = stack.pop() {
        if part.is_empty() {
            continue;
        }
        match query(&field_query(part, fields))? {
            Some(rows) => {
                for r in rows {
                    let Some(q) = r.get("q").and_then(|v| qid(v)) else {
                        continue;
                    };
                    let mut fields = r;
                    fields.remove("q");
                    out.push(Record { qid: q, fields });
                }
            }
            None if part.len() > 1 => {
                println!(
                    "  [Wikidata] {} fiches trop longues à lire d'un coup : coupées en deux",
                    part.len()
                );
                let (a, b) = part.split_at(part.len() / 2);
                stack.push(a);
                stack.push(b);
            }
            // Une seule fiche que Wikidata n'arrive jamais à lire : elle est
            // signalée (journal et journal des erreurs) et laissée de côté,
            // pour ne pas bloquer toutes les autres.
            None => {
                let e = format!(
                    "Wikidata : fiche Q{} trop longue à lire, redemandée au lancement suivant ({})",
                    part[0],
                    last_refusal()
                );
                println!("  ERREUR : {e}");
                crate::log(&e);
                if let Ok(mut list) = UNREADABLE.lock() {
                    list.push(part[0]);
                }
            }
        }
    }
    Ok(out)
}

/// Noms (français, sinon anglais) d'éléments.
pub fn labels(qids: &[u32]) -> Result<HashMap<u32, String>, String> {
    let mut out = HashMap::new();
    for chunk in qids.chunks(2000) {
        let records = fetch(
            chunk,
            &[Field {
                name: "l",
                path: "",
                kind: Kind::Label,
            }],
        )?;
        for r in records {
            let l = r.label("l");
            if !l.is_empty() {
                out.insert(r.qid, l);
            }
        }
    }
    Ok(out)
}
