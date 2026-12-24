// What each target curve is for, where it comes from and its tolerance.
export const TARGET_INFO = {
  house: "Pratique courante, pas une norme : +6 dB à 20 Hz, plate de 250 Hz à 2 kHz, −4,5 dB à 20 kHz.",
  concert:
    "Pour la sonorisation. Aucune norme ni référence vérifiée ne fixe une cible de concert : réglez à l’oreille. " +
    "Le grave est relevé sous 80 Hz, l’aigu descend à partir de 2 kHz.",
  flat: "Réponse plate, sans tolérance.",
  "smpte-x":
    "SMPTE ST 202:2010, tableau 1. Cinémas, auditoriums de mixage et salles de projection de plus de 125 m³ " +
    "(courbe donnée pour 200 à 500 places). Tolérance : ±3 dB de 80 Hz à 2 kHz, plus large aux extrémités. " +
    "Mesure normalisée : bruit rose, tiers d’octave, moyenne de plusieurs places.",
  "ebu-3276":
    "EBU Tech 3276 (1998), figure 2. Salles d’écoute et régies, mono et stéréo. Cible : le niveau moyen " +
    "de 200 Hz à 4 kHz. Tolérance : ±3 dB de 50 Hz à 2 kHz, puis le bas descend de 1 dB par octave jusqu’à 16 kHz. " +
    "Le texte conseille de n’égaliser que sous 300 Hz. Choisissez le lissage 1/3 d’octave pour comparer.",
  "itu-1116":
    "ITU-R BS.1116-3, figure 2. Salles d’écoute pour tests subjectifs. Tolérance : +3 dB partout ; en bas, " +
    "−3 dB de 250 Hz à 2 kHz, puis 2 dB par octave de plus vers 50 Hz et 1,5 dB par octave vers 16 kHz. " +
    "Le niveau moyen est pris de 200 Hz à 4 kHz (bande reprise de l’EBU). Lissage 1/3 d’octave pour comparer.",
  file: "Courbe lue dans votre fichier.",
};

// The tolerance limits as curves, only over the range the standard covers.
export function limitCurves(snapshot) {
  return [
    ["Limite haute", snapshot.upper_db],
    ["Limite basse", snapshot.lower_db],
  ].flatMap(([name, values = []]) => {
    const inside = values.map((_, i) => i).filter((i) => values[i] != null);
    if (!inside.length) return [];
    return [{ name, cls: "limit", freqs: inside.map((i) => snapshot.freqs[i]), values: inside.map((i) => values[i]) }];
  });
}
