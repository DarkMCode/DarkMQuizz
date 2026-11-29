# Base de notoriété de DarkMQuizz

Outil qui construit, sur GitHub Actions, la base de données utilisée par le
jeu DarkMQuizz pour choisir ses questions selon la difficulté. Le code du jeu
n'est pas ici : seulement l'outil, la base (dans « Releases ») et le journal
des erreurs (`journal/erreurs.log`).

## Ce que contient la base

Tous les éléments de tous les thèmes, classés par difficulté (1 = très facile
… 5 = expert) dans chaque plus petit sous-ensemble (ex. un genre et une
décennie), jamais tous ensemble :

| Thème | Source | Notoriété | Sous-ensembles |
|---|---|---|---|
| films, series | TMDB | votes | genre, décennie |
| jeux | IGDB | nombre de notes | genre, décennie, plateforme |
| artistes, albums | Deezer (+ genres Wikidata) | fans | style, sous-style (+ décennie) |
| animaux | iNaturalist | observations validées | classe, ordre, continent |
| pokemon | PokéAPI | visites Wikipédia | génération, type |
| aop | eAmbrosia (registre européen) | visites Wikipédia | type, pays, région |
| pays, regions_fr, etats_us | Wikidata | visites Wikipédia | continent et sous-région / grande région |
| celebrites, citations | Wikidata, Wikiquote | visites Wikipédia | domaine, époque / siècle |
| tableaux | Wikidata | visites Wikipédia | siècle, mouvement |
| monuments | Wikidata | visites Wikipédia | continent, sous-région, type |
| chiens, elements, langues, marques | Wikidata | visites Wikipédia | groupe / famille / continent / secteur |

Visites Wikipédia : toutes les langues additionnées, d'après les fichiers
publics de Wikimédia (aucune demande page par page). Jamais d'image, de son ou
de vidéo dans la base : seulement les identifiants et les liens.

## Fichiers publiés (Releases → « base »)

- `notoriete.db.gz` : la base entière (SQLite) — tables `meta` (date),
  `elements`, `sous_ensembles`, `classement`, `noms`.
- `ajouts-AAAA-MM-JJThhHMM.json.gz` : ce qui a changé à chaque mise à jour
  (le jeu ne télécharge que ça).

## Fonctionnement

- Lancé toutes les 6 heures (onglet « Actions », bouton « Run workflow » pour
  le lancer tout de suite). Chaque lancement reprend là où le précédent s'est
  arrêté.
- Respecte les limites et les temps d'attente de chaque site.
- Une erreur n'arrête pas les autres sources ; elle est notée dans
  `journal/erreurs.log`, avec sa raison.

## Réglages (Settings → Secrets and variables → Actions)

Secrets nécessaires : `TMDB_API_KEY`, `TWITCH_CLIENT_ID`,
`TWITCH_CLIENT_SECRET`.
