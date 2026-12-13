//! Accès au réseau, en respectant les limites de chaque site :
//! - un écart minimum entre deux demandes au même site ;
//! - les temps d'attente demandés par le site (« Retry-After ») ;
//! - Wikidata : au plus 45 s de calcul par minute (limite : 60 s) ;
//! - nouvelles tentatives en cas de surcharge ou de coupure.
//!
//! Les gros fichiers (visites, correspondances) sont téléchargés sur le disque
//! par `curl` (reprise possible en cas de coupure), puis lus ligne par ligne.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

/// Présentation demandée par Wikimédia (nom de l'outil + contact).
pub const USER_AGENT: &str =
    "DarkMQuizzBase/1.0 (https://github.com/DarkMCode/DarkMQuizz; darkmquizz@gmail.com)";

/// Taille maximale d'une réponse lue en mémoire.
const MAX_BODY: u64 = 512 * 1024 * 1024;
/// Nombre de nouvelles tentatives (surcharge, coupure).
const RETRIES: u32 = 6;
/// Temps de calcul Wikidata autorisé par minute.
const WIKIDATA_BUDGET: Duration = Duration::from_secs(45);

/// Échec d'une demande.
#[derive(Debug)]
pub enum Fail {
    /// La page n'existe pas (404, 410).
    NotFound,
    /// Le site a répondu par une erreur (code, début du message).
    Status(u16, String),
    /// Pas de réponse (réseau).
    Network(String),
}

impl Fail {
    pub fn text(&self, url: &str) -> String {
        let site = host(url);
        let text = match self {
            Fail::NotFound => format!("{site} : page introuvable ({url})"),
            Fail::Status(code, msg) => format!("{site} : erreur {code} {}", one_line(msg)),
            Fail::Network(e) => format!("{site} : pas de réponse ({e})"),
        };
        masked(&text)
    }
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .user_agent(USER_AGENT)
            .timeout_connect(Duration::from_secs(30))
            .timeout_read(Duration::from_secs(180))
            .build()
    })
}

/// Paramètres d'adresse qui contiennent une clé secrète.
const SECRET_PARAMS: &[&str] = &["api_key", "key", "client_secret", "access_token", "token"];

/// Réponse d'erreur d'un site, en une ligne pour le journal : le titre
/// d'une page HTML (« Access Denied »), sinon le texte avec ses retours à
/// la ligne et ses espaces répétés réduits à un espace.
pub fn one_line(msg: &str) -> String {
    let lower = msg.to_ascii_lowercase();
    if let Some(start) = lower.find("<title>") {
        let start = start + "<title>".len();
        if let Some(len) = lower[start..].find("</title>") {
            let title = msg[start..start + len]
                .split_whitespace()
                .collect::<Vec<_>>();
            if !title.is_empty() {
                return format!("({})", title.join(" "));
            }
        }
    }
    msg.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Texte sans clés secrètes, pour l'afficher ou l'écrire dans le journal :
/// la valeur de chaque paramètre secret d'une adresse (`?api_key=…`,
/// `&client_secret=…`) est remplacée par `***`, où qu'elle soit dans le texte.
pub fn masked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'scan: while let Some(pos) = rest.find(['?', '&']) {
        out.push_str(&rest[..=pos]);
        rest = &rest[pos + 1..];
        for name in SECRET_PARAMS {
            if let Some(value) = rest.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
                let len = value
                    .find(|c: char| {
                        c == '&'
                            || c == '#'
                            || c == ':'
                            || c == ')'
                            || c == '"'
                            || c.is_whitespace()
                    })
                    .unwrap_or(value.len());
                out.push_str(name);
                out.push_str("=***");
                rest = &value[len..];
                continue 'scan;
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn host(url: &str) -> &str {
    let rest = url.split("://").nth(1).unwrap_or(url);
    rest.split('/').next().unwrap_or(rest)
}

/// Écart de départ entre deux demandes à un même site.
fn base_interval(host: &str) -> Duration {
    let ms = match host {
        "api.themoviedb.org" => 60,
        "api.igdb.com" => 300,
        "api.deezer.com" => 130,
        "api.inaturalist.org" => 1100,
        // Limite officielle : une demande par seconde.
        "musicbrainz.org" => 1100,
        "pokeapi.co" => 100,
        "query.wikidata.org" | "query-next.wikidata.org" => 200,
        _ => 1000,
    };
    Duration::from_millis(ms)
}

/// Plus grand écart possible entre deux demandes à un même site.
const MAX_INTERVAL: Duration = Duration::from_secs(2);

/// Plus grand écart pour un site : MusicBrainz peut demander plus lent.
fn max_interval(host: &str) -> Duration {
    if host == "musicbrainz.org" {
        Duration::from_secs(4)
    } else {
        MAX_INTERVAL
    }
}

/// Rythmes appris, gardés d'un lancement à l'autre avec le travail.
fn rhythms_path() -> std::path::PathBuf {
    std::path::PathBuf::from("travail").join("rythmes.json")
}

/// Écart actuel par site. La plupart des sites (Wikimedia…) ne publient pas
/// leur limite exacte : à chaque refus « trop de demandes » (429), l'écart
/// est allongé de moitié, enregistré, et n'est **jamais** raccourci ensuite.
/// L'outil garde ainsi pour toujours le rythme qui passe sans refus, y
/// compris aux lancements suivants.
fn intervals() -> &'static Mutex<HashMap<String, Duration>> {
    static INTERVALS: OnceLock<Mutex<HashMap<String, Duration>>> = OnceLock::new();
    INTERVALS.get_or_init(|| {
        let learned = std::fs::read_to_string(rhythms_path())
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|j| {
                j.as_object().map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| Some((k.clone(), Duration::from_millis(v.as_u64()?))))
                        .collect()
                })
            })
            .unwrap_or_default();
        Mutex::new(learned)
    })
}

/// Sites qui publient leur limite (Deezer : 50 demandes par 5 secondes) :
/// leur rythme est toujours celui de cette limite, jamais un rythme ralenti
/// gardé d'un lancement précédent ; un refus passager fait seulement
/// attendre quelques secondes.
fn published_limit(host: &str) -> bool {
    host == "api.deezer.com"
}

/// Rythme actuel d'un site (affiché dans le journal).
pub fn current_interval(host: &str) -> Duration {
    interval(host)
}

fn interval(host: &str) -> Duration {
    if published_limit(host) {
        return base_interval(host);
    }
    let map = intervals().lock().unwrap_or_else(|e| e.into_inner());
    map.get(host)
        .copied()
        .unwrap_or_else(|| base_interval(host))
        .max(base_interval(host))
}

/// Refus « trop de demandes » : écart allongé de moitié (au plus
/// `MAX_INTERVAL`) et enregistré.
fn slow_down(host: &str) {
    if published_limit(host) {
        println!("  [{host}] trop de demandes : pause de 5 s (rythme inchangé : limite publiée)");
        block(host, Duration::from_secs(5));
        return;
    }
    let mut map = intervals().lock().unwrap_or_else(|e| e.into_inner());
    let current = map
        .get(host)
        .copied()
        .unwrap_or_else(|| base_interval(host))
        .max(base_interval(host));
    let slower = current.mul_f64(1.5).min(max_interval(host));
    if slower == current {
        return;
    }
    println!(
        "  [{host}] trop de demandes : rythme ralenti pour de bon à une demande toutes les {:.2} s",
        slower.as_secs_f64()
    );
    map.insert(host.to_owned(), slower);
    let json: serde_json::Map<String, serde_json::Value> = map
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::json!(v.as_millis() as u64)))
        .collect();
    let _ = std::fs::create_dir_all("travail");
    if let Err(e) = std::fs::write(rhythms_path(), serde_json::Value::Object(json).to_string()) {
        println!("  ERREUR : rythme de {host} non enregistré ({e})");
    }
}

/// Prochain moment autorisé, par site.
fn turns() -> &'static Mutex<HashMap<String, Instant>> {
    static TURNS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    TURNS.get_or_init(Default::default)
}

/// Attend son tour pour ce site, puis réserve le suivant.
fn wait_turn(host: &str) {
    let wait = {
        let mut turns = turns().lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let next = turns.get(host).copied().unwrap_or(now).max(now);
        turns.insert(host.to_owned(), next + interval(host));
        next - now
    };
    if !wait.is_zero() {
        thread::sleep(wait);
    }
}

/// Bloque ce site pendant `wait` (temps demandé par le site).
fn block(host: &str, wait: Duration) {
    let mut turns = turns().lock().unwrap_or_else(|e| e.into_inner());
    let until = Instant::now() + wait;
    let next = turns.entry(host.to_owned()).or_insert(until);
    *next = (*next).max(until);
}

/// Temps de calcul Wikidata de la dernière minute.
fn wikidata_window() -> &'static Mutex<VecDeque<(Instant, Duration)>> {
    static WINDOW: OnceLock<Mutex<VecDeque<(Instant, Duration)>>> = OnceLock::new();
    WINDOW.get_or_init(Default::default)
}

fn wikidata_wait() {
    loop {
        let wait = {
            let mut window = wikidata_window().lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            while window
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(60))
            {
                window.pop_front();
            }
            let used: Duration = window.iter().map(|(_, d)| *d).sum();
            if used < WIKIDATA_BUDGET {
                return;
            }
            window
                .front()
                .map(|(t, _)| Duration::from_secs(61).saturating_sub(now.duration_since(*t)))
                .unwrap_or(Duration::from_secs(1))
        };
        thread::sleep(wait.max(Duration::from_millis(200)));
    }
}

fn wikidata_record(spent: Duration) {
    let mut window = wikidata_window().lock().unwrap_or_else(|e| e.into_inner());
    window.push_back((Instant::now(), spent));
}

/// Corps d'une demande.
pub enum Body<'a> {
    Empty,
    Form(&'a [(&'a str, &'a str)]),
    Text(&'a str),
}

/// Une demande, avec attentes et nouvelles tentatives.
/// `retry_500` : refaire aussi la demande en cas d'erreur 500 (pas pour
/// Wikidata, où 500 veut dire « trop long » : la demande doit être découpée).
pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Body,
    retry_500: bool,
) -> Result<Vec<u8>, Fail> {
    let site = host(url).to_owned();
    let wikidata = site == "query.wikidata.org" || site == "query-next.wikidata.org";
    let mut attempt = 0;
    loop {
        if wikidata {
            wikidata_wait();
        }
        wait_turn(&site);
        let mut req = agent().request(method, url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let start = Instant::now();
        let result = match body {
            Body::Empty => req.call(),
            Body::Form(form) => req.send_form(form),
            Body::Text(text) => req.send_string(text),
        };
        let outcome = match result {
            Ok(resp) => {
                let mut buf = Vec::new();
                match resp.into_reader().take(MAX_BODY).read_to_end(&mut buf) {
                    Ok(_) => Ok(buf),
                    // Certains sites (ex. eAmbrosia) ferment la connexion sans
                    // le signal de fin habituel : la réponse est pourtant
                    // complète (sa lecture en JSON le vérifie ensuite).
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !buf.is_empty() => {
                        Ok(buf)
                    }
                    Err(e) => Err((None, Fail::Network(e.to_string()))),
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let retry_after = resp
                    .header("Retry-After")
                    .and_then(|v| v.trim().parse::<u64>().ok());
                let text = resp.into_string().unwrap_or_default();
                let short: String = text.chars().take(300).collect();
                let fail = match code {
                    404 | 410 => Fail::NotFound,
                    _ => Fail::Status(code, short.trim().to_owned()),
                };
                Err((retry_after, fail))
            }
            Err(ureq::Error::Transport(t)) => Err((None, Fail::Network(t.to_string()))),
        };
        if wikidata {
            wikidata_record(start.elapsed());
        }
        match outcome {
            Ok(buf) => return Ok(buf),
            Err((retry_after, fail)) => {
                // « Trop de demandes » : 429 en général ; MusicBrainz répond 503
                // (« busy ») quand on dépasse sa limite.
                if matches!(fail, Fail::Status(429, _))
                    || (site == "musicbrainz.org" && matches!(fail, Fail::Status(503, _)))
                {
                    slow_down(&site);
                }
                let again = match &fail {
                    Fail::NotFound => false,
                    // Calcul trop long pour le service (« backend_timeout ») :
                    // la même demande échouerait pareil, elle n'est pas
                    // refaite (celui qui demande la découpe).
                    Fail::Status(504, msg) if msg.contains("backend_timeout") => false,
                    Fail::Status(code, _) => {
                        matches!(code, 408 | 429 | 502 | 503 | 504) || (*code >= 500 && retry_500)
                    }
                    Fail::Network(_) => true,
                };
                if !again || attempt >= RETRIES {
                    return Err(fail);
                }
                // Le temps demandé par le site, sinon de plus en plus long
                // (5 s, 10 s, 20 s… jusqu'à 5 min).
                let wait = retry_after.unwrap_or(5u64 << attempt).clamp(5, 300);
                println!(
                    "  [{site}] {} : nouvel essai dans {wait} s ({}/{RETRIES})",
                    fail.text(url),
                    attempt + 1
                );
                block(&site, Duration::from_secs(wait));
                attempt += 1;
            }
        }
    }
}

/// GET, réponse JSON.
pub fn get_json(url: &str, headers: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    let bytes = request("GET", url, headers, Body::Empty, true).map_err(|f| f.text(url))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{} : réponse illisible ({e})", host(url)))
}

/// GET, réponse JSON ; `None` si la page n'existe pas.
pub fn get_json_opt(
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Option<serde_json::Value>, String> {
    match request("GET", url, headers, Body::Empty, true) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("{} : réponse illisible ({e})", host(url))),
        Err(Fail::NotFound) => Ok(None),
        Err(f) => Err(f.text(url)),
    }
}

/// POST d'un texte, réponse JSON.
pub fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Result<serde_json::Value, String> {
    let bytes = request("POST", url, headers, Body::Text(body), true).map_err(|f| f.text(url))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{} : réponse illisible ({e})", host(url)))
}

/// Le fichier existe-t-il sur le site ?
pub fn exists(url: &str) -> Result<bool, String> {
    match request("HEAD", url, &[], Body::Empty, true) {
        Ok(_) => Ok(true),
        Err(Fail::NotFound) => Ok(false),
        Err(f) => Err(f.text(url)),
    }
}

/// Télécharge un gros fichier sur le disque avec `curl` (reprend là où le
/// téléchargement s'était coupé). `false` si le fichier n'existe pas.
pub fn download(url: &str, path: &Path) -> Result<bool, String> {
    if !exists(url)? {
        return Ok(false);
    }
    let site = host(url).to_owned();
    for attempt in 0..RETRIES {
        wait_turn(&site);
        let status = Command::new("curl")
            .args(["-sS", "-f", "-L", "-C", "-", "-A", USER_AGENT, "-o"])
            .arg(path)
            .arg(url)
            .status()
            .map_err(|e| format!("curl introuvable : {e}"))?;
        if status.success() {
            return Ok(true);
        }
        // 33 : le serveur ne sait pas reprendre ; on recommence de zéro.
        if status.code() == Some(33) {
            let _ = std::fs::remove_file(path);
        }
        thread::sleep(Duration::from_secs(30 << attempt.min(3)));
    }
    Err(format!(
        "{site} : téléchargement impossible ({})",
        masked(url)
    ))
}

/// Lit un fichier compressé ligne par ligne (`lbzip2` ou `gzip` pour
/// décompresser). `f` reçoit chaque ligne, sans le retour à la ligne.
pub fn read_lines(
    path: &Path,
    decompressor: &str,
    mut f: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut child = Command::new(decompressor)
        .arg("-dc")
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{decompressor} introuvable : {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{decompressor} : pas de sortie"))?;
    let mut reader = BufReader::with_capacity(4 << 20, stdout);
    let mut line = Vec::with_capacity(1 << 20);
    let mut result = Ok(());
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                    line.pop();
                }
                if let Err(e) = f(&line) {
                    result = Err(e);
                    break;
                }
            }
            Err(e) => {
                result = Err(format!("lecture de {} : {e}", path.display()));
                break;
            }
        }
    }
    drop(reader);
    let status = child.wait().map_err(|e| e.to_string())?;
    result?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} : fichier abîmé ({decompressor})",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::masked;

    #[test]
    fn cles_masquees() {
        assert_eq!(
            masked("https://api.themoviedb.org/3/movie/1/credits?api_key=abc123"),
            "https://api.themoviedb.org/3/movie/1/credits?api_key=***"
        );
        assert_eq!(
            masked("https://id.twitch.tv/oauth2/token?client_id=x&client_secret=y&grant_type=z"),
            "https://id.twitch.tv/oauth2/token?client_id=x&client_secret=***&grant_type=z"
        );
        assert_eq!(
            masked("https://api.deezer.com/search?q=a"),
            "https://api.deezer.com/search?q=a"
        );
        assert_eq!(
            masked("pas de réponse (https://x.org/a?api_key=abc: Connection reset)"),
            "pas de réponse (https://x.org/a?api_key=***: Connection reset)"
        );
        assert_eq!(
            masked("a (https://x.org/a?keyword=k&key=s)"),
            "a (https://x.org/a?keyword=k&key=***)"
        );
    }

    #[test]
    fn erreur_sur_une_ligne() {
        assert_eq!(
            super::one_line(
                "<HTML><HEAD>\n<TITLE>Access Denied</TITLE>\n</HEAD><BODY>\n<H1>Access Denied</H1>"
            ),
            "(Access Denied)"
        );
        assert_eq!(super::one_line("  Bad\n  gateway  "), "Bad gateway");
    }
}
