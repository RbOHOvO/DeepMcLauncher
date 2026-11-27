/** v26 平面导航与操作图标，以及轻量几何项目图标。 */
export const ICONS = {
  home: `<svg aria-hidden="true" viewBox="0 0 34 34"><polygon class="cut cut-home" fill="currentColor" points="0,16.5 17,2 34,16.5"/><path fill="currentColor" d="M2 19.5H32V34H24.5V23.5H16V34H2Z"/></svg>`,
  versions: `<svg aria-hidden="true" viewBox="0 0 34 34"><path fill="currentColor" d="M7 0H34V27H29V5H7ZM0 7H27V34H0Z"/><path class="cut cut-versions" fill="var(--paper)" d="M3.5 30.5H23.5V10.5Z"/></svg>`,
  downloads: `<svg aria-hidden="true" viewBox="0 0 34 34"><path class="cut cut-dl" fill="currentColor" d="M12.5 1H21.5V9.5H12.5ZM6 12.5H28L17 23.5Z"/><path fill="currentColor" d="M2 21H7V29H27V21H32V34H2Z"/></svg>`,
  assistant: `<svg aria-hidden="true" viewBox="0 0 34 34"><path fill="currentColor" d="M17 0 34 17 17 34 0 17Z"/><path class="cut cut-ai" fill="var(--paper)" d="M11 12H24L21 15.5H8ZM13 18.5H22L19 22H10Z"/></svg>`,
  settings: `<svg aria-hidden="true" viewBox="0 0 34 34"><path fill="currentColor" fill-rule="evenodd" d="M0 0H34V34H0ZM5 5V29H29V5Z"/><path fill="currentColor" d="M16 5H18V8H16ZM26 16H29V18H26ZM16 26H18V29H16ZM5 16H8V18H5Z"/><rect class="cut cut-set-core" x="12" y="12" width="10" height="10" fill="currentColor"/></svg>`,
  sliders: `<svg viewBox="0 0 34 34" aria-hidden="true"><path fill="currentColor" d="M1 7H8V3H16V7H33V11H16V15H8V11H1ZM1 23H20V19H28V23H33V27H28V31H20V27H1Z"/></svg>`,
  search: `<svg class="dl-search-ico" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><circle cx="7" cy="7" r="4.8"/><path d="M10.8 10.8 14.5 14.5"/></svg>`,
  play: `<svg width="13" height="15" viewBox="0 0 13 15" aria-hidden="true"><path fill="currentColor" d="M0 0 13 7.5 0 15Z"/></svg>`,
  check: `<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M2 6.5 4.8 9.2 10 3"/></svg>`,
  chevron: `<svg class="sw-chev" viewBox="0 0 10 6" aria-hidden="true"><path fill="currentColor" d="M0 0h10L5 6z"/></svg>`,
  folder: `<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 4h6l2 2h8v10H2ZM4 8v6h12V8Z"/></svg>`,
  ban: `<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="6" cy="6" r="4.5"/><path d="M3 3 9 9"/></svg>`,
} as const;

export const PROJECT_FALLBACK_ICON = `<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 2h7v7H2ZM11 2h7v7h-7ZM2 11h7v7H2ZM11 11h7v7h-7Z"/></svg>`;
