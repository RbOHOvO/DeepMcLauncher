/** v26 ochre 首页壁纸的原始 SVG 图层。 */
export default `
  <defs>
    <pattern id="hero-hatch-ochre" width="13" height="13" patternUnits="userSpaceOnUse">
      <path d="M-1 1 1 -1 M-1 14 14 -1 M12 14 14 12" fill="none" stroke="var(--sculpt-hatch)" stroke-width="1.15"/>
    </pattern>
  </defs>
  <g class="sc-layer" data-depth="1" data-axis="x" data-plate="drafting">
    <path d="M35 34H540 M172 5V56 M172 246V630" stroke="var(--sculpt-draft)" stroke-width="1.4" fill="none"/>
    <path d="M68 252H154V490L68 540Z" fill="url(#hero-hatch-ochre)"/>
  </g>
  <g class="sc-layer" data-depth="2" data-axis="y" data-plate="obsidian-plinth">
    <path d="M125 652V634L857 258V652Z" fill="var(--sculpt-wedge)" stroke="var(--sculpt-wedge-outline)" stroke-width="1.25"/>
    <g stroke="var(--wp-cut)" stroke-width="3.2" stroke-linejoin="round">
      <path d="M289 586V559H742L762 579V586Z" fill="var(--wp-dark)"/>
      <path d="M228 614V586H797L819 608V614Z" fill="var(--sig)"/>
      <path d="M158 655V614H853L879 640V655Z" fill="var(--wp-dark)"/>
    </g>
  </g>
  <g class="sc-layer" data-depth="3" data-axis="x" data-plate="solar-disc">
    <g class="amb amb-solar">
    <path d="M608 56H784L608 232Z" fill="var(--sig)"/>
    <path d="M792 64V240H616Z" fill="var(--sig)"/>
    </g>
  </g>
  <g class="sc-layer" data-depth="4" data-axis="diag" data-plate="blaze-head">
    <g class="amb amb-blaze-head">
    <g fill="var(--wp-dark)" stroke="var(--wp-cut)" stroke-width="3.5" stroke-linejoin="round">
      <path d="M616 151 704 208V421L616 364Z"/>
      <path d="M424 419 616 364 704 421 512 476Z"/>
    </g>
    <g transform="matrix(24 -6.875 0 26.625 424 206)">
      <path d="M0 0H8V8H0Z" fill="var(--wp-light)"/>
      <path d="M0 0H1V1H2.5V0H4V2H5V1H7V0H8V5H7V8H6V6H5V5H3V6H2V8H1V5H0Z" fill="var(--sig)"/>
      <path d="M.5 2.75h2.25v1.4H.5Z M5 2.75h2.5v1.4H5Z" fill="var(--blaze-eye)"/>
      <path d="M.5 2.75h2.25l-.14 .16H.65Z M5 2.75h2.5l-.15 .16h-2.2Z" fill="var(--wp-light)"/>
    </g>
    </g>
  </g>
  <g class="sc-layer" data-depth="5" data-axis="y" data-plate="blaze-rods">
      <g transform="translate(532 46)"><g class="amb amb-blaze-rod" style="--dur:5.4s;--del:0s;--ox:2.2px;--oy:-4.2px">
        <path d="M0 0 -21 12.124v83l21 12.124 21 -12.124v-83Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -21 12.124v83L0 83Z" fill="var(--sig)"/>
        <path d="M0 0 21 12.124v83L0 83Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 83l21 12.124 -21 12.124 -21 -12.124Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
      <g transform="translate(390 139)"><g class="amb amb-blaze-rod" style="--dur:5.6s;--del:-0.9s;--ox:1.8px;--oy:-4.8px">
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)"/>
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
      <g transform="translate(350 386)"><g class="amb amb-blaze-rod" style="--dur:5.2s;--del:-1.8s;--ox:-2.0px;--oy:-4.6px">
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)"/>
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
      <g transform="translate(535 482)"><g class="amb amb-blaze-rod" style="--dur:5.0s;--del:-2.7s;--ox:-2.4px;--oy:-3.8px">
        <path d="M0 0 -20 11.547v52l20 11.547 20 -11.547v-52Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -20 11.547v52L0 52Z" fill="var(--sig)"/>
        <path d="M0 0 20 11.547v52L0 52Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 52l20 11.547 -20 11.547 -20 -11.547Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
      <g transform="translate(747 172)"><g class="amb amb-blaze-rod" style="--dur:5.6s;--del:-3.6s;--ox:2.0px;--oy:-4.8px">
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)"/>
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
      <g transform="translate(749 398)"><g class="amb amb-blaze-rod" style="--dur:5.4s;--del:-4.5s;--ox:-1.8px;--oy:-4.4px">
        <path d="M0 0 -24 13.856v107l24 13.856 24 -13.856v-107Z" fill="none" stroke="var(--wp-cut)" stroke-width="3" stroke-linejoin="round"/>
        <path d="M0 0 -24 13.856v107L0 107Z" fill="var(--sig)"/>
        <path d="M0 0 24 13.856v107L0 107Z" fill="var(--wp-dark)" stroke="var(--wp-rim)"/>
        <path d="M0 107l24 13.856 -24 13.856 -24 -13.856Z" fill="var(--wp-light)" stroke="var(--sig)" stroke-width="0.9" stroke-linejoin="round"/>
      </g></g>
  </g>
`;
