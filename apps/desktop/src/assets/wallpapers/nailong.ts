/** v26 nailong（奶黄 · 奶龙）构成主义首页壁纸的原始 SVG 五层视差图层。 */
export default `
  <defs>
    <pattern id="hero-hatch-nailong" width="12" height="12" patternUnits="userSpaceOnUse">
      <path d="M-1 1 1 -1 M-1 13 13 -1 M11 13 13 11" stroke="var(--sculpt-hatch)" stroke-width="1.2" shape-rendering="geometricPrecision" fill="none"/>
    </pattern>
    <clipPath id="nl-stage-clip"><rect x="120" y="34" width="768" height="638"/></clipPath>
  </defs>
  <g class="sc-layer" data-axis="x" data-depth="1" data-plate="drafting">
    <path d="M35 34H513 M172 7V56 M156 256V647" stroke="var(--sculpt-draft)" stroke-width="1.2" fill="none"/>
    <path d="M68 258H150V444L68 526Z" fill="url(#hero-hatch-nailong)"/>
  </g>
  <g clip-path="url(#nl-stage-clip)">
    <g class="sc-layer" data-axis="diag" data-depth="2" data-plate="nl-beams">
      <g transform="translate(410 34) scale(0.616)">
        <polygon points="0,0 404,0 582,316 218,390" fill="var(--nl-red)"/>
        <polygon points="-22,0 16,0 206,434 182,516 -22,154" fill="var(--wp-dark)"/>
        <polygon points="-24,846 98,1024 -112,1024 -158,956" fill="var(--wp-dark)"/>
        <polygon points="481,0 500,0 704,362 686,374" fill="var(--wp-dark)"/>
        <polygon points="534,212 550,204 654,388 638,398" fill="var(--wp-dark)"/>
        <polygon points="596,314 662,276 704,350 638,394" fill="var(--wp-dark)"/>
        <polygon points="518,192 662,106 674,126 530,212" fill="var(--nl-red)"/>
        <polygon points="654,270 788,192 788,332 704,380" fill="var(--nl-red)"/>
        <polygon points="522,784 788,576 788,728 584,888" fill="var(--nl-red)"/>
        <polygon points="368,880 426,834 548,1024 460,1024" fill="var(--wp-accent)"/>
        <polygon points="468,840 518,808 656,1024 584,1024" fill="var(--nl-red)"/>
      </g>
    </g>
    <g class="sc-layer" data-axis="y" data-depth="3" data-plate="nl-body">
      <g class="amb amb-nailong-body"><g transform="translate(410 34) scale(0.616)">
        <path d="M210,336 C192,262 206,184 264,142 C320,102 406,104 464,160 C486,182 510,218 548,278 L763,602 L680,664 L594,580 L504,724 L232,692 L248,632 L262,538 L224,376 Z" fill="var(--wp-accent)"/>
        <line x1="484" y1="184" x2="763" y2="602" stroke="var(--wp-dark)" stroke-width="3.2"/>
        <polygon points="204,488 286,528 212,806 58,724" fill="var(--wp-accent)"/>
        <polygon points="304,468 342,464 256,648 248,642" fill="var(--nl-red)"/>
        <polygon points="244,624 522,704 434,832 232,696" fill="var(--nl-cream)"/>
        <polygon points="592,580 676,660 444,840 434,832" fill="var(--wp-dark)"/>
        <polygon points="232,696 434,832 372,884 454,1024 142,1024 206,798" fill="var(--wp-dark)"/>
        <line x1="176" y1="1024" x2="434" y2="832" stroke="var(--paper)" stroke-width="4.5"/>
      </g></g>
    </g>
    <g class="sc-layer" data-axis="diag" data-depth="4" data-plate="nl-face-hand">
      <g class="amb amb-nailong-body"><g transform="translate(410 34) scale(0.616)">
        <circle cx="226" cy="256" r="39" fill="var(--nl-cream)"/>
        <circle cx="386" cy="204" r="44" fill="var(--nl-cream)"/>
        <g class="amb amb-nailong-pupils">
          <circle cx="215" cy="259" r="24" fill="var(--nl-pupil)"/>
          <circle cx="370" cy="207" r="28" fill="var(--nl-pupil)"/>
        </g>
        <polygon points="254,344 352,299 356,307 258,352" fill="var(--nl-pupil)"/>
        <g class="amb amb-nailong-hand">
          <polygon points="205,360 238,354 248,398 258,398 292,352 318,376 266,406 326,404 324,426 266,428 266,440 338,440 336,464 294,468 286,526 204,486" fill="var(--nl-pupil)"/>
        </g>
      </g></g>
    </g>
    <g class="sc-layer" data-axis="x" data-depth="5" data-plate="nl-shapes">
      <g transform="translate(410 34) scale(0.616)">
        <g class="amb amb-nailong-orb">
          <circle cx="118" cy="848" r="92" fill="var(--nl-red)"/>
        </g>
        <polygon points="264,884 336,834 368,882 296,932" fill="var(--nl-red)"/>
        <g class="amb amb-nailong-sq">
          <polygon points="628,914 662,884 692,918 658,948" fill="var(--wp-dark)"/>
        </g>
      </g>
    </g>
  </g>
`;
