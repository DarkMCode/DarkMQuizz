//! La base de travail (SQLite, dans `travail/`) et son export pour le jeu
//! (`sortie/notoriete.db`).
//!
//! - `meta` : date de la recherche, réglages enregistrés.
//! - `items` : un élément (film, pays, célébrité…) **dans un sous-ensemble**
//!   (ex. « genre=28;decennie=1990 »), avec sa notoriété et sa difficulté dans
//!   ce sous-ensemble (1 = très facile … 5 = expert), son nom, son identifiant
//!   à la source, son lien (image, son…) et des données en plus (JSON).
//! - `progress` : les étapes déjà faites (reprise).
//! - `candidats` : éléments Wikidata repérés pour un thème, en attente de
//!   leur fiche (base de travail seulement).

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

pub struct Db {
    conn: Connection,
    /// Marque des modifications de ce lancement (pour les « ajouts »).
    stamp: String,
}

/// Un élément à enregistrer.
pub struct Item {
    pub theme: &'static str,
    pub subset: String,
    /// Identifiant à la source (numéro TMDB, code de pays, Q-id Wikidata…).
    pub id: String,
    pub name: String,
    /// Notoriété (votes, notes, fans, observations, visites…).
    pub notoriety: u64,
    /// Lien de l'image ou du son (l'identifiant permet de le retrouver s'il
    /// ne marche plus).
    pub link: String,
    /// Données en plus (autres noms, critères, réponses, dates, chiffres), JSON.
    pub data: String,
}

fn err(e: rusqlite::Error) -> String {
    format!("base : {e}")
}

impl Db {
    pub fn open(path: &Path, stamp: &str) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let conn = Connection::open(path).map_err(err)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS items (
                 theme TEXT NOT NULL,
                 subset TEXT NOT NULL,
                 id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 notoriety INTEGER NOT NULL,
                 difficulty INTEGER NOT NULL DEFAULT 0,
                 link TEXT NOT NULL,
                 data TEXT NOT NULL,
                 modifie TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY (theme, subset, id)
             );
             CREATE INDEX IF NOT EXISTS items_id ON items (theme, id);
             CREATE INDEX IF NOT EXISTS items_modifie ON items (modifie);
             CREATE TABLE IF NOT EXISTS progress (
                 step TEXT PRIMARY KEY
             );
             CREATE TABLE IF NOT EXISTS candidats (
                 theme TEXT NOT NULL,
                 qid INTEGER NOT NULL,
                 fait INTEGER NOT NULL DEFAULT 0,
                 info TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY (theme, qid)
             );
             CREATE INDEX IF NOT EXISTS candidats_attente ON candidats (theme, fait, qid);
             CREATE TABLE IF NOT EXISTS noms (
                 cle TEXT PRIMARY KEY,
                 nom TEXT NOT NULL
             );",
        )
        .map_err(err)?;
        Ok(Self {
            conn,
            stamp: stamp.to_owned(),
        })
    }

    pub fn conn(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// L'étape est-elle déjà faite (reprise) ?
    pub fn done(&self, step: &str) -> Result<bool, String> {
        self.conn
            .query_row("SELECT 1 FROM progress WHERE step = ?1", [step], |_| Ok(()))
            .optional()
            .map(|r| r.is_some())
            .map_err(err)
    }

    /// Enregistre des éléments et marque l'étape faite, d'un seul coup : une
    /// étape interrompue au milieu sera simplement refaite.
    pub fn save_step(&mut self, step: &str, items: &[Item]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO items (theme, subset, id, name, notoriety, link, data, modifie)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (theme, subset, id) DO UPDATE SET
                         name = excluded.name,
                         notoriety = excluded.notoriety,
                         link = excluded.link,
                         data = excluded.data,
                         modifie = excluded.modifie
                     WHERE items.name IS NOT excluded.name
                        OR items.notoriety IS NOT excluded.notoriety
                        OR items.link IS NOT excluded.link
                        OR items.data IS NOT excluded.data",
                )
                .map_err(err)?;
            for item in items {
                insert
                    .execute(params![
                        item.theme,
                        item.subset,
                        item.id,
                        item.name,
                        item.notoriety.min(i64::MAX as u64) as i64,
                        item.link,
                        item.data,
                        self.stamp
                    ])
                    .map_err(err)?;
            }
            if !step.is_empty() {
                tx.execute("INSERT OR IGNORE INTO progress (step) VALUES (?1)", [step])
                    .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Remplace toutes les entrées d'un thème par `items` et marque l'étape
    /// faite, d'un seul coup (les entrées qui n'existent plus disparaissent).
    pub fn replace_theme(&mut self, theme: &str, step: &str, items: &[Item]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            tx.execute("DELETE FROM items WHERE theme = ?1", [theme])
                .map_err(err)?;
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO items (theme, subset, id, name, notoriety, link, data, modifie)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (theme, subset, id) DO UPDATE SET
                         name = excluded.name,
                         notoriety = excluded.notoriety,
                         link = excluded.link,
                         data = excluded.data,
                         modifie = excluded.modifie",
                )
                .map_err(err)?;
            for item in items {
                insert
                    .execute(params![
                        item.theme,
                        item.subset,
                        item.id,
                        item.name,
                        item.notoriety.min(i64::MAX as u64) as i64,
                        item.link,
                        item.data,
                        self.stamp
                    ])
                    .map_err(err)?;
            }
            tx.execute("INSERT OR IGNORE INTO progress (step) VALUES (?1)", [step])
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Oublie les étapes qui commencent par `prefix` (elles seront refaites).
    pub fn forget(&self, prefix: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM progress WHERE substr(step, 1, length(?1)) = ?1",
                [prefix],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Rejoue l'avancement des lancements interrompus (annulés), dans
    /// l'ordre : fichiers `<numéro du lancement>.db` du dossier `dir`, posés
    /// par le fichier de lancement après la reprise de la dernière copie
    /// complète. Chaque fichier est supprimé une fois rejoué.
    pub fn replay_progress(&mut self, dir: &Path) -> Result<(), String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        let mut files: Vec<(u64, std::path::PathBuf)> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "db"))
            .filter_map(|p| {
                let run = p.file_stem()?.to_str()?.parse().ok()?;
                Some((run, p))
            })
            .collect();
        files.sort();
        for (run, file) in files {
            self.conn
                .execute(
                    "ATTACH DATABASE ?1 AS rejeu",
                    [file.to_string_lossy().as_ref()],
                )
                .map_err(err)?;
            let mut last = 0i64;
            let mut count = 0usize;
            self.conn.execute_batch("BEGIN").map_err(err)?;
            loop {
                let chunk: Vec<(i64, String)> = {
                    let mut stmt = self
                        .conn
                        .prepare(
                            "SELECT n, sql FROM rejeu.avancement_changes WHERE n > ?1 ORDER BY n LIMIT 10000",
                        )
                        .map_err(err)?;
                    let rows = stmt
                        .query_map([last], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map_err(err)?;
                    rows.collect::<Result<_, _>>().map_err(err)?
                };
                if chunk.is_empty() {
                    break;
                }
                for (n, sql) in &chunk {
                    self.conn
                        .execute_batch(sql)
                        .map_err(|e| format!("reprise du lancement {run}, changement {n} : {e}"))?;
                    last = *n;
                    count += 1;
                }
            }
            self.conn.execute_batch("COMMIT").map_err(err)?;
            self.conn
                .execute_batch("DETACH DATABASE rejeu")
                .map_err(err)?;
            std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            println!(
                "Reprise : avancement du lancement interrompu {run} rejoué ({count} changements)."
            );
        }
        let _ = std::fs::remove_dir(dir);
        Ok(())
    }

    /// Note chaque changement de la base pendant ce lancement dans `file`
    /// (table `avancement_changes` : instructions SQL qui le refont), pour qu'un
    /// lancement annulé ne perde rien : le fichier de lancement en envoie une
    /// copie sur GitHub toutes les 10 minutes. Déclencheurs temporaires : la
    /// base elle-même n'est pas modifiée. Dans un déclencheur, SQLite refuse
    /// un nom de table précédé de sa base : la table a donc un nom unique
    /// (`avancement_changes`), trouvé sans préfixe dans la base attachée.
    pub fn record_progress(&mut self, file: &Path) -> Result<(), String> {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", file.display()));
        }
        self.conn
            .execute(
                "ATTACH DATABASE ?1 AS avancement",
                [file.to_string_lossy().as_ref()],
            )
            .map_err(err)?;
        self.conn
            .execute_batch(
                "PRAGMA busy_timeout = 30000;
                 PRAGMA avancement.journal_mode = WAL;
                 CREATE TABLE avancement.avancement_changes (n INTEGER PRIMARY KEY, sql TEXT NOT NULL);",
            )
            .map_err(err)?;
        let tables: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT name FROM main.sqlite_master
                     WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                )
                .map_err(err)?;
            let rows = stmt.query_map([], |r| r.get(0)).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        for table in tables {
            let columns: Vec<String> = {
                let mut stmt = self
                    .conn
                    .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                    .map_err(err)?;
                let rows = stmt.query_map([], |r| r.get(0)).map_err(err)?;
                rows.collect::<Result<_, _>>().map_err(err)?
            };
            let names = columns
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(",");
            let values = columns
                .iter()
                .map(|c| format!("quote(NEW.\"{c}\")"))
                .collect::<Vec<_>>()
                .join(" || ',' || ");
            let insert = format!(
                "'INSERT OR REPLACE INTO \"{table}\" (rowid,{names}) VALUES (' || NEW.rowid || ',' || {values} || ')'"
            );
            let delete = format!("'DELETE FROM \"{table}\" WHERE rowid = ' || OLD.rowid");
            self.conn
                .execute_batch(&format!(
                    "CREATE TEMP TRIGGER avancement_{table}_ajout AFTER INSERT ON main.\"{table}\"
                     BEGIN INSERT INTO avancement_changes (sql) VALUES ({insert}); END;
                     CREATE TEMP TRIGGER avancement_{table}_modif AFTER UPDATE ON main.\"{table}\"
                     BEGIN
                         INSERT INTO avancement_changes (sql) VALUES ({delete});
                         INSERT INTO avancement_changes (sql) VALUES ({insert});
                     END;
                     CREATE TEMP TRIGGER avancement_{table}_suppr AFTER DELETE ON main.\"{table}\"
                     BEGIN INSERT INTO avancement_changes (sql) VALUES ({delete}); END;"
                ))
                .map_err(err)?;
        }
        Ok(())
    }

    /// Marque une étape faite (sans éléments).
    pub fn mark(&mut self, step: &str) -> Result<(), String> {
        self.save_step(step, &[])
    }

    /// Change la notoriété des éléments d'un thème (toutes leurs entrées).
    pub fn set_notoriety(&mut self, theme: &str, values: &[(String, u64)]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut update = tx
                .prepare_cached(
                    "UPDATE items SET notoriety = ?3, modifie = ?4
                     WHERE theme = ?1 AND id = ?2 AND notoriety IS NOT ?3",
                )
                .map_err(err)?;
            for (id, n) in values {
                update
                    .execute(params![
                        theme,
                        id,
                        (*n).min(i64::MAX as u64) as i64,
                        self.stamp
                    ])
                    .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Marque de ce lancement (colonne `modifie` des entrées changées).
    pub fn stamp(&self) -> String {
        self.stamp.clone()
    }

    /// Remplace les données des éléments d'un thème (toutes leurs entrées),
    /// marquées comme modifiées pour être publiées. Rend le nombre
    /// d'éléments changés.
    pub fn set_data(&mut self, theme: &str, values: &[(String, String)]) -> Result<usize, String> {
        let tx = self.conn.transaction().map_err(err)?;
        let mut count = 0;
        {
            let mut update = tx
                .prepare_cached(
                    "UPDATE items SET data = ?3, modifie = ?4
                     WHERE theme = ?1 AND id = ?2 AND data IS NOT ?3",
                )
                .map_err(err)?;
            for (id, data) in values {
                if update
                    .execute(params![theme, id, data, self.stamp])
                    .map_err(err)?
                    > 0
                {
                    count += 1;
                }
            }
        }
        tx.commit().map_err(err)?;
        Ok(count)
    }

    /// Noms des valeurs des critères (ex. « Q1234 » → « Impressionnisme »),
    /// pour l'affichage dans le jeu.
    pub fn save_names(&mut self, names: &[(String, String)]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO noms (cle, nom) VALUES (?1, ?2)
                     ON CONFLICT (cle) DO UPDATE SET nom = excluded.nom",
                )
                .map_err(err)?;
            for (k, v) in names {
                insert.execute(params![k, v]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Tous les noms déjà connus.
    pub fn all_names(&self) -> Result<std::collections::HashMap<String, String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT cle, nom FROM noms")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// (identifiant, sous-ensemble) de toutes les entrées d'un thème.
    pub fn subsets(&self, theme: &str) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, subset FROM items WHERE theme = ?1")
            .map_err(err)?;
        let rows = stmt
            .query_map([theme], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Identifiants (distincts) des éléments d'un thème.
    pub fn ids(&self, theme: &str) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT id FROM items WHERE theme = ?1")
            .map_err(err)?;
        let rows = stmt
            .query_map([theme], |r| r.get::<_, String>(0))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Classe par difficulté chaque sous-ensemble d'un thème : 5 tranches
    /// égales par rang de notoriété (les plus connus = 1, très facile).
    pub fn classify(&mut self, theme: &str) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute(
            "UPDATE items SET difficulty = r.d, modifie = ?2
             FROM (
                 SELECT subset AS s, id AS i,
                        (ROW_NUMBER() OVER (PARTITION BY subset ORDER BY notoriety DESC, id) - 1)
                            * 5 / COUNT(*) OVER (PARTITION BY subset) + 1 AS d
                 FROM items WHERE theme = ?1
             ) AS r
             WHERE items.theme = ?1 AND items.subset = r.s AND items.id = r.i
               AND items.difficulty IS NOT r.d",
            params![theme, self.stamp],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    /// Nombre d'entrées d'un thème.
    pub fn count(&self, theme: &str) -> Result<u64, String> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM items WHERE theme = ?1",
                [theme],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n.max(0) as u64)
            .map_err(err)
    }

    /// Thèmes présents dans la base.
    pub fn themes(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT theme FROM items ORDER BY theme")
            .map_err(err)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Ajoute des candidats Wikidata pour un thème.
    pub fn add_candidates(&mut self, theme: &str, qids: &[u32]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut insert = tx
                .prepare_cached("INSERT OR IGNORE INTO candidats (theme, qid) VALUES (?1, ?2)")
                .map_err(err)?;
            for q in qids {
                insert.execute(params![theme, i64::from(*q)]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Ajoute des éléments en attente avec une information chacun.
    pub fn add_pending_info(&mut self, key: &str, list: &[(u32, String)]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO candidats (theme, qid, info) VALUES (?1, ?2, ?3)",
                )
                .map_err(err)?;
            for (id, info) in list {
                insert
                    .execute(params![key, i64::from(*id), info])
                    .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Prochains éléments en attente, avec leur information.
    pub fn pending_info(&self, key: &str, limit: usize) -> Result<Vec<(u32, String)>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT qid, info FROM candidats WHERE theme = ?1 AND fait = 0 ORDER BY qid LIMIT ?2",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![key, limit as i64], |r| {
                Ok((r.get::<_, i64>(0)? as u32, r.get::<_, String>(1)?))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Prochains candidats sans fiche.
    pub fn pending_candidates(&self, theme: &str, limit: usize) -> Result<Vec<u32>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT qid FROM candidats WHERE theme = ?1 AND fait = 0 ORDER BY qid LIMIT ?2",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![theme, limit as i64], |r| r.get::<_, i64>(0))
            .map_err(err)?;
        rows.map(|r| r.map(|q| q as u32))
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)
    }

    pub fn count_candidates(&self, theme: &str, pending: bool) -> Result<u64, String> {
        let sql = if pending {
            "SELECT COUNT(*) FROM candidats WHERE theme = ?1 AND fait = 0"
        } else {
            "SELECT COUNT(*) FROM candidats WHERE theme = ?1"
        };
        self.conn
            .query_row(sql, [theme], |r| r.get::<_, i64>(0))
            .map(|n| n.max(0) as u64)
            .map_err(err)
    }

    /// Fiches que Wikidata n'a pas pu envoyer : marquées « à refaire » (2),
    /// hors de la liste du lancement en cours.
    pub fn skip_candidates(&mut self, theme: &str, qids: &[u32]) -> Result<(), String> {
        for q in qids {
            self.conn
                .execute(
                    "UPDATE candidats SET fait = 2 WHERE theme = ?1 AND qid = ?2",
                    params![theme, i64::from(*q)],
                )
                .map_err(err)?;
        }
        Ok(())
    }

    /// Ces fiches redeviennent à faire (si elles sont dans ce thème).
    pub fn retry_qids(&mut self, theme: &str, qids: &[u32]) -> Result<(), String> {
        for q in qids {
            self.conn
                .execute(
                    "UPDATE candidats SET fait = 0 WHERE theme = ?1 AND qid = ?2",
                    params![theme, i64::from(*q)],
                )
                .map_err(err)?;
        }
        Ok(())
    }

    /// Au début d'un lancement : les fiches « à refaire » redeviennent à faire.
    pub fn retry_candidates(&mut self, theme: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE candidats SET fait = 0 WHERE theme = ?1 AND fait = 2",
                [theme],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Enregistre les fiches d'un lot de candidats et les marque faites.
    pub fn save_candidates(
        &mut self,
        theme: &str,
        qids: &[u32],
        items: &[Item],
    ) -> Result<(), String> {
        self.save_step("", items)?;
        let tx = self.conn.transaction().map_err(err)?;
        {
            let mut update = tx
                .prepare_cached("UPDATE candidats SET fait = 1 WHERE theme = ?1 AND qid = ?2")
                .map_err(err)?;
            for q in qids {
                update.execute(params![theme, i64::from(*q)]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    /// Copie pour le jeu, sans doublons : la date, les éléments (une fois
    /// chacun), les sous-ensembles, le classement (sous-ensemble, difficulté,
    /// élément) et les noms des critères.
    pub fn export(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let _ = std::fs::remove_file(path);
        let target = path.to_string_lossy().to_string();
        self.conn
            .execute("ATTACH DATABASE ?1 AS sortie", [target.as_str()])
            .map_err(err)?;
        let result = self.conn.execute_batch(
            "CREATE TABLE sortie.meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO sortie.meta SELECT key, value FROM meta WHERE key = 'date';
             CREATE TABLE sortie.elements (
                 theme TEXT NOT NULL,
                 id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 notoriety INTEGER NOT NULL,
                 link TEXT NOT NULL,
                 data TEXT NOT NULL,
                 PRIMARY KEY (theme, id)
             ) WITHOUT ROWID;
             INSERT OR IGNORE INTO sortie.elements
                 SELECT theme, id, name, notoriety, link, data FROM items;
             CREATE TABLE sortie.sous_ensembles (
                 n INTEGER PRIMARY KEY,
                 theme TEXT NOT NULL,
                 subset TEXT NOT NULL,
                 UNIQUE (theme, subset)
             );
             INSERT INTO sortie.sous_ensembles (theme, subset)
                 SELECT DISTINCT theme, subset FROM items ORDER BY theme, subset;
             CREATE TABLE sortie.classement (
                 sous_ensemble INTEGER NOT NULL,
                 difficulty INTEGER NOT NULL,
                 id TEXT NOT NULL,
                 PRIMARY KEY (sous_ensemble, difficulty, id)
             ) WITHOUT ROWID;
             INSERT INTO sortie.classement
                 SELECT s.n, i.difficulty, i.id FROM items AS i
                 JOIN sortie.sous_ensembles AS s ON s.theme = i.theme AND s.subset = i.subset;
             CREATE TABLE sortie.noms (cle TEXT PRIMARY KEY, nom TEXT NOT NULL) WITHOUT ROWID;
             INSERT INTO sortie.noms SELECT cle, nom FROM noms;",
        );
        let detach = self.conn.execute_batch("DETACH DATABASE sortie");
        result.map_err(err)?;
        detach.map_err(err)
    }

    /// Les entrées modifiées après `since` (marque d'un lancement), en JSON :
    /// le jeu ne télécharge que ça.
    pub fn changes_since(&self, since: &str) -> Result<(usize, String), String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT theme, subset, id, name, notoriety, difficulty, link, data
                 FROM items WHERE modifie > ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([since], |r| {
                Ok(serde_json::json!({
                    "theme": r.get::<_, String>(0)?,
                    "subset": r.get::<_, String>(1)?,
                    "id": r.get::<_, String>(2)?,
                    "name": r.get::<_, String>(3)?,
                    "notoriety": r.get::<_, i64>(4)?,
                    "difficulty": r.get::<_, i64>(5)?,
                    "link": r.get::<_, String>(6)?,
                    "data": r.get::<_, String>(7)?,
                }))
            })
            .map_err(err)?;
        let list = rows.collect::<Result<Vec<_>, _>>().map_err(err)?;
        let mut stmt = self
            .conn
            .prepare("SELECT cle, nom FROM noms")
            .map_err(err)?;
        let names = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(err)?
            .map(|r| r.map(|(k, v)| (k, serde_json::Value::String(v))))
            .collect::<Result<serde_json::Map<String, serde_json::Value>, _>>()
            .map_err(err)?;
        let count = list.len();
        let date = self.meta("date")?.unwrap_or_default();
        let json = serde_json::json!({ "date": date, "items": list, "noms": names });
        Ok((count, json.to_string()))
    }
}
