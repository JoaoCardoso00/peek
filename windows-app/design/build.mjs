// Gera o logotipo e o ícone do Keep em SVG. Uso: node design/build.mjs
// Depois, scripts/make-icon.ps1 converte para os formatos usados pelo app.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const out = (name, text) => writeFileSync(fileURLToPath(new URL(name, import.meta.url)), text);

const INK = "#161317";
const R = 72; // raio das letras redondas (linha do meio do traço)
const SW = 42; // espessura do traço
const CY = 224; // centro das letras minúsculas

const PURPLE = { bg: "#4752c4", text: "#ffffff" };

/** "e" de traço contínuo; a barra fica um pouco abaixo do centro para o olho caber. */
function letterE(cx, cy = CY, r = R, bar = 8) {
  const dx = Math.sqrt(r * r - bar * bar);
  const end = (54 * Math.PI) / 180;
  const x = cx + r * Math.cos(end);
  const y = cy + r * Math.sin(end);
  return `M ${cx - dx} ${cy + bar} H ${cx + dx} A ${r} ${r} 0 1 0 ${x.toFixed(1)} ${y.toFixed(1)}`;
}

const eye = (x, y, r) => `
  <circle cx="${x}" cy="${y}" r="${r}" fill="${INK}"/>
  <circle cx="${x - r * 0.34}" cy="${y - r * 0.36}" r="${r * 0.3}" fill="#fff"/>
  <circle cx="${x + r * 0.38}" cy="${y + r * 0.34}" r="${r * 0.12}" fill="#fff" opacity=".75"/>`;

/** Focinho grande, como na foto tirada de perto. Desenhado em torno de (0,0), 150 de largura. */
const nose = (x, y, scale, halo) => `
  <g transform="translate(${x} ${y}) scale(${scale})">
    <path d="M -74 -16 C -76 -50 -40 -58 0 -58 C 40 -58 76 -50 74 -16 C 72 16 38 34 18 46 C 8 54 -8 54 -18 46 C -38 34 -72 16 -74 -16 Z"
      fill="url(#nose)" stroke="${halo}" stroke-width="${12 / scale}" paint-order="stroke" stroke-linejoin="round"/>
    <path d="M -50 -2 C -52 -22 -24 -22 -19 -5 C -16 8 -26 17 -37 14 C -30 8 -34 -2 -50 -2 Z" fill="#050405"/>
    <path d="M 50 -2 C 52 -22 24 -22 19 -5 C 16 8 26 17 37 14 C 30 8 34 -2 50 -2 Z" fill="#050405"/>
    <ellipse cx="-14" cy="-38" rx="30" ry="10" fill="#fff" opacity=".26" transform="rotate(-6 -14 -38)"/>
    <circle cx="24" cy="-36" r="4" fill="#fff" opacity=".3"/>
    <path d="M 0 24 V 48" stroke="#050405" stroke-width="5" stroke-linecap="round"/>
  </g>`;

/** Chapéu de cowboy. (0,0) é o meio da base da copa; 360 de largura. */
const hat = (x, y, scale, angle) => `
  <g transform="translate(${x} ${y}) rotate(${angle}) scale(${scale})">
    <path d="M -180 -22 C -170 -34 -148 -22 -118 -12 C -80 0 80 0 118 -12 C 148 -22 170 -34 180 -22 C 186 8 118 38 0 38 C -118 38 -186 8 -180 -22 Z" fill="#8a4f2d"/>
    <path d="M -180 -22 C -170 -34 -148 -22 -118 -12 C -80 0 80 0 118 -12 C 148 -22 170 -34 180 -22 C 160 -2 100 14 0 14 C -100 14 -160 -2 -180 -22 Z" fill="#a8663b"/>
    <path d="M -88 -4 C -90 -48 -78 -108 -48 -116 C -28 -121 -14 -100 0 -98 C 14 -100 28 -121 48 -116 C 78 -108 90 -48 88 -4 C 56 14 -56 14 -88 -4 Z" fill="url(#felt)"/>
    <path d="M -89 -32 C -50 -16 50 -16 89 -32 L 88 -6 C 56 12 -56 12 -88 -6 Z" fill="#1f1614"/>
    <path d="M -52 -102 C -66 -84 -70 -62 -72 -44" stroke="#fff" stroke-opacity=".16" stroke-width="9" fill="none" stroke-linecap="round"/>
    <path d="M 0 -96 C -4 -78 -4 -60 0 -46" stroke="#5e3118" stroke-opacity=".45" stroke-width="6" fill="none" stroke-linecap="round"/>
  </g>`;

const defs = `
  <defs>
    <radialGradient id="nose" cx=".42" cy=".3" r=".8">
      <stop offset="0" stop-color="#4a444d"/><stop offset=".55" stop-color="#201c22"/><stop offset="1" stop-color="#0d0b0e"/>
    </radialGradient>
    <linearGradient id="felt" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#bd7a48"/><stop offset="1" stop-color="#955530"/>
    </linearGradient>
  </defs>`;

function wordmark(p) {
  const height = 450;
  const top = 18;
  const e1 = 266;
  const e2 = 470;
  const mid = (e1 + e2) / 2;
  const pX = 600;
  const letters = [
    `M 58 76 V ${CY + R}`, // haste do k
    `M 140 ${CY - R + 4} L 62 ${CY + 20}`,
    `M 92 ${CY - 4} L 146 ${CY + R}`,
    letterE(e1),
    letterE(e2),
    `M ${pX} ${CY - R} V ${CY + R + 76}`, // haste do p
    `M ${pX} ${CY} a ${R} ${R} 0 1 0 ${R * 2} 0 a ${R} ${R} 0 1 0 ${-R * 2} 0`
  ];
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 ${height}" width="800" height="${height}" role="img" aria-label="keep">${defs}
  <rect width="800" height="${height}" rx="56" fill="${p.bg}"/>
  <g transform="translate(0 ${top})">
    <path d="${letters.join(" ")}" fill="none" stroke="${p.text}" stroke-width="${SW}" stroke-linecap="round" stroke-linejoin="round"/>
    ${eye(e1, CY - 24, 21)}${eye(e2, CY - 24, 21)}
    ${nose(mid, CY + 98, 0.86, p.bg)}
    ${hat(mid, CY - R - 34, 0.8, -7)}
  </g>
</svg>`;
}

/** Só o rosto, para o ícone do app. `small` tira os detalhes que somem em 16–24 px. */
function icon(small) {
  const e = (cx) =>
    small
      ? `<circle cx="${cx}" cy="302" r="62" fill="#fff"/>${eye(cx, 302, 38)}`
      : `<path d="${letterE(cx, 294, 64, 8)}" fill="none" stroke="#fff" stroke-width="34" stroke-linecap="round" stroke-linejoin="round"/>${eye(cx, 272, 20)}`;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512" role="img" aria-label="Keep">${defs}
  <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#6573ff"/><stop offset="1" stop-color="#3f49b6"/></linearGradient>
  <rect x="8" y="8" width="496" height="496" rx="112" fill="url(#bg)"/>
  ${e(164)}${e(348)}
  ${nose(256, 408, small ? 1.22 : 1.12, "#434db9")}
  ${hat(256, 170, small ? 1.26 : 1.18, -7)}
</svg>`;
}

out("keep-logo.svg", wordmark(PURPLE));
out("keep-icone.svg", icon(false));
out("keep-icone-pequeno.svg", icon(true));
console.log("ok");
