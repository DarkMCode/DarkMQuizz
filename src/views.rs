//! Visites Wikipédia, **toutes langues additionnées**, pour chaque élément
//! Wikidata, d'après les fichiers publics de Wikimédia (pas de demandes page
//! par page) :
//! - `pageview_complete/monthly` : les visites de chaque page de chaque
//!   Wikipédia pendant un mois (visiteurs humains seulement) ;
//! - `page_props` de chaque Wikipédia : à quel élément Wikidata correspond
//!   chaque page.
//!
//! Les 12 derniers mois disponibles au premier lancement, puis chaque nouveau
//! mois s'ajoute. Résultat : `travail/vues.bin` (visites par numéro Q).

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use crate::{http, minutes_left, temp_dir, time_left, Ctx, Res, Stop};

const DUMPS: &str = "https://dumps.wikimedia.org";
const SITEMATRIX: &str =
    "https://meta.wikimedia.org/w/api.php?action=sitematrix&smtype=language&format=json&formatversion=2";
/// Mois pris au premier lancement.
const FIRST_MONTHS: u32 = 12;
/// Temps minimum pour commencer les correspondances, puis un mois.
const MINUTES_FOR_MAPPING: u64 = 150;
const MINUTES_FOR_MONTH: u64 = 75;

pub fn views_path() -> PathBuf {
    PathBuf::from("travail").join("vues.bin")
}

/// Visites par numéro Q (vide si pas encore calculé).
pub fn load() -> Result<Vec<u32>, String> {
    let path = views_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|f| BufReader::new(f).read_to_end(&mut bytes))
        .map_err(|e| format!("{} : {e}", path.display()))?;
    Ok(bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

fn save(views: &[u32]) -> Result<(), String> {
    let path = views_path();
    let tmp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        for v in views {
            w.write_all(&v.to_le_bytes())?;
        }
        w.flush()
    };
    write().map_err(|e| format!("{} : {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{} : {e}", path.display()))
}

/// Mois (année, mois) précédant `(year, month)` de `n` mois.
fn back(year: u32, month: u32, n: u32) -> (u32, u32) {
    let index = year * 12 + (month - 1) - n;
    (index / 12, index % 12 + 1)
}

fn month_url(year: u32, month: u32) -> String {
    format!(
        "{DUMPS}/other/pageview_complete/monthly/{year}/{year}-{month:02}/pageviews-{year}{month:02}-user.bz2"
    )
}

pub fn check() -> Result<(), String> {
    let (year, month, _, _) = crate::today();
    // Le mois d'avant-avant est toujours publié.
    let (y, m) = back(year, month, 2);
    if !http::exists(&month_url(y, m))? {
        return Err(format!("fichier de visites {y}-{m:02} introuvable"));
    }
    if wikis()?.is_empty() {
        return Err("liste des Wikipédias vide".into());
    }
    Ok(())
}

/// Les Wikipédias : (code des fichiers de visites, nom de base).
/// Ex. (« en.wikipedia », « enwiki »).
fn wikis() -> Result<Vec<(String, String)>, String> {
    let json = http::get_json(SITEMATRIX, &[])?;
    let matrix = json["sitematrix"]
        .as_object()
        .ok_or("liste des Wikipédias illisible")?;
    let mut out = Vec::new();
    for (key, lang) in matrix {
        if key == "count" || key == "specials" {
            continue;
        }
        for site in lang["site"].as_array().into_iter().flatten() {
            if site["code"].as_str() != Some("wiki") {
                continue;
            }
            let (Some(url), Some(db)) = (site["url"].as_str(), site["dbname"].as_str()) else {
                continue;
            };
            let host = http::host(url);
            if let Some(code) = host.strip_suffix(".org") {
                out.push((code.to_owned(), db.to_owned()));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Mois à traiter (pas encore faits), du plus ancien au plus récent.
fn pending_months(ctx: &Ctx) -> Result<Vec<(u32, u32)>, String> {
    let start = match ctx.db.meta("vues_debut")? {
        Some(s) => {
            let (y, m) = s.split_once('-').ok_or("vues_debut illisible")?;
            (
                y.parse::<u32>().map_err(|e| e.to_string())?,
                m.parse::<u32>().map_err(|e| e.to_string())?,
            )
        }
        None => {
            let (y, m) = back(ctx.year, ctx.month, FIRST_MONTHS + 1);
            ctx.db.set_meta("vues_debut", &format!("{y}-{m:02}"))?;
            (y, m)
        }
    };
    let mut months = Vec::new();
    let (mut y, mut m) = start;
    // Jusqu'au mois dernier (s'il est déjà publié).
    let last = back(ctx.year, ctx.month, 1);
    while (y, m) <= last {
        if !ctx.db.done(&format!("vues2:{y}-{m:02}"))? {
            months.push((y, m));
        }
        if m == 12 {
            y += 1;
            m = 1;
        } else {
            m += 1;
        }
    }
    Ok(months)
}

/// Correspondances page → élément d'une Wikipédia, triées par page.
type Mapping = Vec<(u32, u32)>;

/// Lit les champs d'une ligne « INSERT INTO `page_props` VALUES (…),(…); »
/// et donne (page, nom, valeur) de chaque ligne de la table.
fn page_props_rows(line: &[u8], mut f: impl FnMut(&[u8], &[u8], &[u8])) {
    // Les lignes de la table : soit « INSERT … VALUES (…),(…); » sur une
    // ligne, soit une ligne par rangée « (…), » après un « VALUES » seul.
    if line.starts_with(b"CREATE") || line.starts_with(b"--") || line.starts_with(b"/*") {
        return;
    }
    let mut i = find(line, b"VALUES").map(|p| p + 6).unwrap_or(0);
    let n = line.len();
    let mut fields: Vec<&[u8]> = Vec::with_capacity(4);
    while i < n {
        if line[i] != b'(' {
            i += 1;
            continue;
        }
        i += 1;
        fields.clear();
        // Les champs jusqu'à la parenthèse fermante.
        loop {
            if i >= n {
                return;
            }
            if line[i] == b'\'' {
                i += 1;
                let begin = i;
                while i < n && line[i] != b'\'' {
                    if line[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                fields.push(&line[begin..i.min(n)]);
                i += 1;
            } else {
                let begin = i;
                while i < n && line[i] != b',' && line[i] != b')' {
                    i += 1;
                }
                fields.push(&line[begin..i]);
            }
            if i >= n {
                return;
            }
            if line[i] == b')' {
                i += 1;
                break;
            }
            i += 1; // la virgule
        }
        if fields.len() >= 3 {
            f(fields[0], fields[1], fields[2]);
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 10 {
        return None;
    }
    let mut n: u64 = 0;
    for b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + u64::from(b - b'0');
    }
    u32::try_from(n).ok()
}

/// Correspondances d'une Wikipédia (vide si le fichier n'existe pas).
/// Grandes Wikipédias : sans leurs correspondances, les visites seraient
/// fausses ; leur absence est une erreur.
const MAJOR: &[&str] = &[
    "enwiki", "frwiki", "dewiki", "eswiki", "itwiki", "jawiki", "ruwiki", "ptwiki", "zhwiki",
    "nlwiki", "plwiki", "arwiki", "svwiki", "ukwiki", "kowiki",
];

/// Correspondances d'une Wikipédia, d'après le fichier `page_props` du
/// dossier daté le plus récent (généré le 1er de chaque mois) ; `None` si
/// aucun des 4 derniers mois n'en a.
fn mapping(db: &str, dir: &Path, year: u32, month: u32) -> Result<Option<Mapping>, String> {
    let path = dir.join(format!("{db}-page_props.sql.gz"));
    let mut found = false;
    for k in 0..4 {
        let (y, m) = back(year, month, k);
        let date = format!("{y}{m:02}01");
        let url = format!("{DUMPS}/{db}/{date}/{db}-{date}-page_props.sql.gz");
        if http::download(&url, &path)? {
            found = true;
            break;
        }
    }
    if !found {
        return Ok(None);
    }
    let mut out = Vec::new();
    let result = http::read_lines(&path, "gzip", |line| {
        page_props_rows(line, |page, name, value| {
            if name == b"wikibase_item" {
                if let (Some(p), Some(q)) = (
                    parse_u32(page),
                    value.strip_prefix(b"Q").and_then(parse_u32),
                ) {
                    out.push((p, q));
                }
            }
        });
        Ok(())
    });
    let _ = std::fs::remove_file(&path);
    result?;
    out.sort_unstable();
    out.dedup_by_key(|(p, _)| *p);
    out.shrink_to_fit();
    Ok(Some(out))
}

/// `lbzip2` (rapide) s'il est installé, sinon `bzip2` (toujours présent).
fn bz2_tool() -> &'static str {
    let fast = std::process::Command::new("lbzip2")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if fast {
        "lbzip2"
    } else {
        "bzip2"
    }
}

/// Ajoute les visites d'un mois.
fn add_month(
    year: u32,
    month: u32,
    codes: &HashMap<Vec<u8>, usize>,
    maps: &[Mapping],
    views: &mut Vec<u32>,
    dir: &Path,
) -> Res<bool> {
    let url = month_url(year, month);
    let path = dir.join(format!("pageviews-{year}{month:02}.bz2"));
    println!("  {year}-{month:02} : téléchargement…");
    if !http::download(&url, &path)? {
        // Pas encore publié : ce sera pour un prochain lancement.
        println!("  {year}-{month:02} : pas encore publié.");
        return Ok(false);
    }
    println!("  {year}-{month:02} : lecture…");
    let mut current: Option<(Vec<u8>, Option<usize>)> = None;
    let mut lines: u64 = 0;
    let mut matched: u64 = 0;
    let mut stopped = false;
    let result = http::read_lines(&path, bz2_tool(), |line| {
        lines += 1;
        if lines.is_multiple_of(50_000_000) {
            println!("    {} millions de lignes", lines / 1_000_000);
            if time_left().is_err() {
                stopped = true;
                return Err("temps écoulé".into());
            }
        }
        let mut parts = line.split(|b| *b == b' ');
        let (Some(code), Some(_title), Some(page), Some(_access), Some(total)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Ok(());
        };
        let wiki = match &current {
            Some((c, w)) if c.as_slice() == code => *w,
            _ => {
                let w = codes.get(code).copied();
                current = Some((code.to_vec(), w));
                w
            }
        };
        let (Some(wiki), Some(page), Some(total)) = (wiki, parse_u32(page), parse_u32(total))
        else {
            return Ok(());
        };
        let map = &maps[wiki];
        if let Ok(pos) = map.binary_search_by_key(&page, |(p, _)| *p) {
            let q = map[pos].1 as usize;
            if q >= views.len() {
                views.resize(q + 1, 0);
            }
            views[q] = views[q].saturating_add(total);
            matched += 1;
        }
        Ok(())
    });
    let _ = std::fs::remove_file(&path);
    if stopped {
        return Err(Stop::Time);
    }
    result?;
    println!(
        "  {year}-{month:02} : {} millions de lignes, {} millions reliées à Wikidata",
        lines / 1_000_000,
        matched / 1_000_000
    );
    if matched < 1_000_000 {
        // Rien d'enregistré : le mois sera refait.
        return Err(format!(
            "{year}-{month:02} : seulement {matched} visites reliées à Wikidata (bien trop peu)"
        )
        .into());
    }
    Ok(true)
}

pub fn build(ctx: &mut Ctx) -> Res {
    let months = pending_months(ctx)?;
    if months.is_empty() {
        println!("Visites à jour.");
        return Ok(());
    }
    println!(
        "Mois à ajouter : {}",
        months
            .iter()
            .map(|(y, m)| format!("{y}-{m:02}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if minutes_left() < MINUTES_FOR_MAPPING {
        return Err(Stop::Time);
    }
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;

    // 1. Correspondances page → élément Wikidata de chaque Wikipédia.
    let wikis = wikis()?;
    let mut codes = HashMap::new();
    let mut maps = Vec::with_capacity(wikis.len());
    let mut total = 0usize;
    for (i, (code, db)) in wikis.iter().enumerate() {
        time_left()?;
        let map = match mapping(db, &dir, ctx.year, ctx.month)? {
            Some(map) if map.is_empty() && MAJOR.contains(&db.as_str()) => {
                return Err(format!(
                    "fichier page_props de {db} lu, mais aucun lien page → Wikidata dedans"
                )
                .into());
            }
            Some(map) => map,
            None if MAJOR.contains(&db.as_str()) => {
                return Err(format!(
                    "fichier page_props introuvable pour {db} (dossiers datés des 4 derniers mois)"
                )
                .into());
            }
            None => {
                println!("  ({db} : pas de fichier page_props, Wikipédia ignorée)");
                Vec::new()
            }
        };
        total += map.len();
        if (i + 1) % 25 == 0 || i + 1 == wikis.len() {
            println!(
                "  Correspondances : {}/{} Wikipédias ({db}), {} millions de pages",
                i + 1,
                wikis.len(),
                total / 1_000_000
            );
        }
        codes.insert(code.as_bytes().to_vec(), maps.len());
        maps.push(map);
    }
    if total < 10_000_000 {
        return Err(format!(
            "seulement {total} pages reliées à Wikidata pour toutes les Wikipédias (bien trop peu)"
        )
        .into());
    }

    // 2. Les mois, un par un (chacun enregistré dès qu'il est fini).
    let mut views = load()?;
    for (y, m) in months {
        if minutes_left() < MINUTES_FOR_MONTH {
            return Err(Stop::Time);
        }
        // Un mois interrompu n'est pas enregistré : il sera refait en entier.
        if add_month(y, m, &codes, &maps, &mut views, &dir)? {
            save(&views)?;
            ctx.db.mark(&format!("vues2:{y}-{m:02}"))?;
        }
    }
    // Les notoriétés des thèmes Wikipédia sont mises à jour par `wikidata`.
    ctx.db.set_meta("vues_modifiees", "1")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lecture_page_props() {
        let line = b"INSERT INTO `page_props` VALUES (12,'displaytitle','l\\'a, (b)',NULL),(12,'wikibase_item','Q42',NULL),(15,'wikibase_item','Q7',NULL);";
        let mut got = Vec::new();
        page_props_rows(line, |p, n, v| {
            if n == b"wikibase_item" {
                got.push((parse_u32(p), v.to_vec()));
            }
        });
        assert_eq!(
            got,
            vec![(Some(12), b"Q42".to_vec()), (Some(15), b"Q7".to_vec())]
        );
    }

    #[test]
    fn lecture_page_props_une_ligne_par_rangee() {
        let mut got = Vec::new();
        for line in [
            &b"INSERT INTO `page_props` VALUES"[..],
            b"(12,'wikibase_item','Q42',NULL),",
            b"(15,'displaytitle','x',NULL);",
        ] {
            page_props_rows(line, |p, n, v| {
                if n == b"wikibase_item" {
                    got.push((parse_u32(p), v.to_vec()));
                }
            });
        }
        assert_eq!(got, vec![(Some(12), b"Q42".to_vec())]);
    }

    #[test]
    fn mois_precedents() {
        assert_eq!(back(2026, 11, 2), (2026, 9));
        assert_eq!(back(2026, 1, 1), (2025, 12));
        assert_eq!(back(2026, 1, 13), (2024, 12));
    }
}
