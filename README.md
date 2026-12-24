# Calibra EQ

Calage de sonorisation : bruit rose, mesure au micro, comparaison à une courbe cible,
réglages d'EQ à saisir à la main ou écrits dans une Behringer Wing, une X32 ou une Midas M32. macOS 26.

> **Attention au niveau sonore.** Cette application envoie du bruit rose dans une sonorisation et
> peut modifier l'EQ, les délais, la polarité et les coupures (mutes) d'une console. Un mauvais
> réglage de gain peut abîmer des enceintes ou l'audition. Commencez très bas, montez doucement,
> gardez la main sur la console, et ne l'utilisez pas pendant un concert. Logiciel expérimental,
> fourni sans aucune garantie.

## Ce qui est vérifié

| | Sur du vrai matériel | En simulation et tests seulement |
|---|---|---|
| Behringer Wing Compact (firmware 3.1.1) | découverte, noms des sorties, lecture des EQ, écriture et remise d'un délai de sortie | écriture de l'EQ par l'application de bout en bout, boucle automatique, calage séquentiel complet |
| X32 / M32 | rien | tout le pilote |
| Mesure | une mesure avec le micro d'un MacBook et la Wing en USB | compensation de la dérive d'horloge, précision, courbes de normes, SPL |

## Télécharger

L'application compilée est dans les [versions publiées](https://github.com/NinoBlz/calibra-eq/releases)
(Mac Apple Silicon). Voir aussi le [journal des versions](CHANGELOG.md).

## Utiliser

Après compilation (voir « Développer »), l'application est dans `target/release/bundle/macos/Calibra EQ.app`.

1. Mode « Démonstration » : salle virtuelle, aucun son n'est émis.
2. Mode « Carte son » : micro de mesure sur une entrée, retour direct de la sortie sur une
   autre (ou « Interne »), sortie vers une voie de la console. Commencer à niveau bas
   et monter. Échap arrête le son.

## Vérifier une mesure

- **Courbes enregistrées** : jusqu'à trois, superposées à la mesure en cours (amplitude et
  phase), conservées après fermeture. Pratique pour comparer avant et après une correction.
- **Réponse impulsionnelle** : le pic doit tomber sur le trait du délai compensé.
- **Suivre le délai** : revérifie toutes les 2 s et ne change qu'après deux lectures
  concordantes (écart de plus de 0,5 ms), car chaque changement relance la moyenne.

## Niveaux et spectre

- **RTA** en tiers d'octave, niveau en dB(A), dB(C) ou dB(Z), Fast ou Slow, Leq et maximum.
- **Couper le bruit rose** écoute la salle sans émettre de son.
- **Calibration SPL** : bruit coupé, saisir le niveau du calibreur (94 ou 114 dB) ou celui d'un
  sonomètre posé à côté du micro. Elle est gardée pour la même entrée et le même canal ; à
  refaire si le gain du préampli change. Ce n'est pas un sonomètre homologué.

## Console

La section « Console » permet d'essayer toute la chaîne sur une console simulée, ou de se
connecter à une console sur le réseau :

- **Wing** : mains et matrices ; seul l'EQ « STD », actif, mix à 100 % est modifié, et seulement
  ses 6 bandes centrales.
- **X32 / M32** (OSC, UDP 10023) : main stéréo, main mono et matrices ; seules les bandes réglées
  sur « PEQ » d'un EQ actif sont modifiées. Coupe-bas, plateaux et VEQ ne sont pas touchés.

Les réglages d'origine sont sauvegardés dans
`~/Library/Application Support/com.calibra.eq/sauvegardes` avant la première écriture, chaque
écriture est relue, et « Revenir aux réglages d'origine » les remet.

À vérifier sur votre console, enceintes coupées, avant tout usage : la connexion, les noms des
sorties, la lecture et l'écriture des bandes, « Revenir aux réglages d'origine » et la forme
réelle des filtres.

## Développer

    export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
    cargo test --workspace
    node --test app/ui/tests/*.mjs
    cargo run -p calibra-cli -- simulate
    cd app/src-tauri && cargo tauri build

| Dossier | Rôle |
|---|---|
| `crates/calibra-core` | bruit rose, fonction de transfert, délai, lissage, cibles |
| `crates/calibra-solver` | filtres dans les limites de l'appareil |
| `crates/calibra-audio` | carte son |
| `crates/calibra-device` | interface commune des consoles |
| `crates/calibra-driver-wing` | pilote Behringer Wing (libwing) |
| `crates/calibra-driver-x32` | pilote X32 / M32 (OSC) |
| `crates/calibra-engine` | séance de mesure, salle virtuelle |
| `crates/calibra-cli` | ligne de commande |
| `app` | interface (Tauri) |

Pas encore fait : validation complète sur du matériel réel, comparaison avec Smaart ou Open
Sound Meter, autres consoles, amplificateurs, filtres en plateau.

## Licence

MIT, voir [LICENSE](LICENSE). Projet indépendant, sans lien avec Behringer, Midas ni Rational
Acoustics. Le pilote Wing utilise [libwing](https://crates.io/crates/libwing).
