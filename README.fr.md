[English](README.md) · **Français**

# roselet-sync

Un petit serveur pour vos propres machines [Roselet](https://github.com/hermash-git/Roselet). Il garde **un seul fichier chiffré** et son numéro de version, et **ne peut pas le lire** : la clé ne quitte jamais vos machines, et c’est Roselet qui fusionne.

> État : fonctionne avec **Roselet 0.6.0 ou plus récent**, dans Réglages › Synchronisation. Elle y est encore **expérimentale** : faites d’abord un export chiffré (Réglages › Import et export).

Un programme d’environ 1 Mo, sans base de données ni page web. Il sert une seule personne, ou plusieurs qui ne se voient jamais ([espaces](#plusieurs-personnes)).

## Installer avec Docker

Pour un PC (amd64) ou un Raspberry Pi avec un système 64 bits (arm64).

1. Copiez [compose.yml](compose.yml) dans un dossier et lancez-le :

   ```sh
   docker compose up -d
   ```

2. Autorisez chaque machine. Le jeton s’affiche **une seule fois** :

   ```sh
   docker compose exec roselet-sync /roselet-sync add mon-pc
   ```

3. Mettez HTTPS devant. Avec Tailscale, seuls vos appareils peuvent le joindre :

   ```sh
   sudo tailscale serve --bg --https=8470 http://127.0.0.1:8470
   ```

   L’adresse est alors `https://<machine>.<tailnet>.ts.net:8470`. Tout autre proxy HTTPS convient ; autorisez des envois de 16 Mo (`client_max_body_size 16m;` avec nginx).

**N’ouvrez jamais le port lui-même sur Internet** : sans HTTPS, les jetons passent en clair.

## Commandes

| Commande | Usage |
|---|---|
| `add <machine>` | autorise une machine et affiche son jeton |
| `revoke <machine>` | refuse une machine aussitôt, sans toucher aux autres |
| `machines` | liste les machines autorisées |
| `versions [<espace>]` | liste les versions gardées |

Une machine est perdue ou volée : révoquez-la. Elle garde ce qu’elle avait déjà téléchargé, protégé par son mot de passe maître : changez les mots de passe importants.

## Plusieurs personnes

Donnez un **espace** à chaque personne : son fichier, son historique, ses machines et son code de synchronisation. Un jeton n’ouvre que son propre espace, et rien ne montre que les autres existent.

```sh
docker compose exec roselet-sync /roselet-sync create alice
docker compose exec roselet-sync /roselet-sync add alice/portable
```

`spaces` les liste avec leur taille, et `delete alice --yes` supprime un espace avec son fichier, son historique et ses jetons. Un espace prend 320 Mo au plus (20 versions de 16 Mo), et un espace très actif ne retarde pas les autres.

Les espaces ne servent pas à partager des hôtes entre personnes. Celui qui tient le serveur ne peut pas lire les fichiers, mais il voit les noms des espaces et des machines, les dates et les tailles, et il peut supprimer un fichier. Avec Tailscale, l’autre personne doit aussi avoir accès à votre machine (un partage Tailscale, par exemple).

## Ce que sait le serveur

- **Il sait :** les noms des espaces et des machines, quand chacune a envoyé un fichier, et la taille du fichier.
- **Il ne sait pas :** les hôtes, les utilisateurs, les mots de passe, les clés, les réglages, ni la clé du fichier. Un fichier qui n’est pas chiffré est refusé.
- **Quelqu’un qui prend le contrôle du serveur** peut supprimer le fichier, ou en redonner un ancien. Il ne peut ni le lire, ni en fabriquer un faux.
- Les jetons font 256 bits de hasard ; seul leur SHA-256 est gardé. Ni jeton ni contenu n’est écrit dans le journal.
- Le programme tourne sans droits d’administrateur, sur un système en lecture seule, et n’écrit que dans `/data`.

## Sauvegarde

Tout est dans le volume `data` : `spaces/` (les 20 dernières versions de chaque espace, chiffrées) et `tokens/` (noms et empreintes des jetons). Copiez-le quand vous voulez, même pendant que le serveur tourne.

## Sans Docker

```sh
cargo build --release
ROSELET_SYNC_DATA=/srv/roselet-sync ./target/release/roselet-sync serve
```

`ROSELET_SYNC_LISTEN` change l’adresse et le port (`127.0.0.1:8470` par défaut).

## Protocole

Chaque demande porte `Authorization: Bearer <jeton>`, sauf `/v1/health`.

| Demande | Réponse |
|---|---|
| `GET /v1/data` | fichier courant, son numéro dans l’en-tête `roselet-version` ; 204 s’il n’y en a pas encore |
| `GET /v1/data/{n}` | version `n`, si elle est encore gardée |
| `GET /v1/versions` | versions gardées : `version`, `machine`, `size`, `at` (JSON, la plus récente d’abord) |
| `PUT /v1/data` | nouvelle version, faite à partir du numéro donné dans `roselet-base` (0 la première fois) |

Un `PUT` répond 409 et le numéro courant si une autre version est arrivée avant : rien n’est écrit, la machine fusionne et recommence. Autres refus : 401 (jeton), 413 (plus de 16 Mo), 422 (pas un fichier age), 428 (sans `roselet-base`), 429 (trop de mauvais jetons), 503 (occupé).

## Licence

`MIT OR Apache-2.0`
