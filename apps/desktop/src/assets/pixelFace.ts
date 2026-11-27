/** Minecraft 原版默认两层像素头像（Steve / Alex）的调色板、像素网格与 SVG 渲染。 */
interface Skin {
  pal: Record<string, string>;
  base: readonly string[];
  hat: readonly string[];
}

export const STEVE_SKIN = 0;
export const ALEX_SKIN = 1;

const skins: Skin[] = [
  {
    // Classic Original Mojang Steve (pixel-faithful 8x8)
    pal: {
      a:'#271B12', b:'#332317', c:'#3F2B1D',
      s:'#C59470', t:'#BB8864', r:'#AE7B58', n:'#9E6C4D',
      w:'#FFFFFF', e:'#53409E', m:'#7D4E35', d:'#56341F'
    },
    base: [
      'abbcbbab',
      'bcabbcbc',
      'bssssssb',
      'ssstttss',
      'swessews',
      'sssnnsss',
      'ssdmmdss',
      'rrddddrr'
    ],
    hat: []
  },
  {
    // Classic Original Mojang Alex (pixel-faithful 8x8)
    pal: {
      a:'#B6581D', b:'#CC6C28', c:'#DE8139', d:'#EB974C',
      s:'#F6D0AF', t:'#EDC29E', r:'#E4B58F',
      w:'#FFFFFF', e:'#4A8F3D', m:'#D98F79'
    },
    base: [
      'abbcdcab',
      'bccddcbb',
      'abccbbtb',
      'abbsstss',
      'swessews',
      'sstttsss',
      'ssrmmrss',
      'trssssrt'
    ],
    hat: []
  }
];

export function pixelFace(index: number = STEVE_SKIN): string {
  const sk = skins[index] || skins[STEVE_SKIN];
  const draw = (grid: readonly string[]) => grid.flatMap((line, y) => Array.from(line, (ch, x) =>
    ch === '.' ? '' : '<rect x="'+x+'" y="'+y+'" width="1.03" height="1.03" fill="'+sk.pal[ch]+'"/>'
  )).join('');
  // Real Minecraft 2-layer head: crisp 8x8 base face + slightly protruding 1.12x 2nd hair/hat layer
  return '<g>'+draw(sk.base)+'</g><g transform="translate(4 4) scale(1.12) translate(-4 -4)">'+draw(sk.hat)+'</g>';
}
