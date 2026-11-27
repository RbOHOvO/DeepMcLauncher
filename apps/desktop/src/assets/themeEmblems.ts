/** v25 五款等比设置海报及 v26 的 216×90 原始 SVG 包装。 */
import { THEMES, type ThemeFamily } from "./wallpapers";

export const themeEmblems = {
  cobalt: `
      <g style="--wp-accent:var(--sig);--wp-light:var(--em-light);--wp-dark:var(--em-dark);--wp-rim:var(--em-rim)">
      <path d="M0 0H216L75 90H0Z M134 90 216 32V90Z" fill="var(--wp-accent)"/>
      <path d="M0 90V66L91 0H166L43 90Z M128 90 216 18V40L156 90Z" fill="var(--wp-dark)" class="wp-rim"/>
      <path fill="var(--paper)" d="M0 0H49L0 45Z"/>
      <path fill="url(#print-hatch-cobalt)" d="M0 0H49L0 45Z"/>
      <g transform="translate(-149 -21) scale(.25)">
      <path d="M932 287 968 297 956 369 926 411 912 454 911 470 899 483 892 442 908 419 923 395 930 363Z" fill="var(--wp-accent)"/>
      <path d="M1054 127 1123 133 1236 232 1169 200 1193 233 1241 269 1372 449 1312 428 1504 541 1673 651V785L1450 595 1526 765 1417 656 1335 539 1249 424 1217 489 1168 417 1224 397 1165 316 1141 323 1109 257 1085 260Z" fill="var(--wp-accent)"/>
      <path d="M1169 200 1236 232 1259 255 1194 235Z M1312 428 1477 485 1661 570 1504 541Z M1217 489 1249 424 1417 655 1430 714Z" fill="var(--wp-dark)" class="wp-rim"/>
      <path d="M1099 180 1169 243 1204 313 1164 264 1115 222 1107 198Z" fill="var(--wp-dark)"/>
      <path d="M707 936 831 590 824 550 954 424 952 306 1013 278 1087 249 1109 232 1109 258 1141 323 1165 316 1224 397 1255 407 1171 421 1209 477 1217 489 1208 498 1345 836 1215 936Z" fill="var(--wp-dark)" class="wp-rim"/>
      <path d="M740 907 836 616 824 550 881 488 876 462 893 440 900 483 912 470 923 427 950 374 975 331 990 376 966 387 970 409 949 420 952 435 933 450 831 553 848 642 843 666 821 742 785 848Z" fill="var(--wp-light)"/>
      <path d="M883 538 943 477 955 466 1013 430 958 488Z" fill="var(--wp-light)"/>
      <path d="M949 420 970 409 977 452 957 464Z" fill="var(--wp-accent)"/>
      <path d="M1044 427 1052 386 1141 323 1165 316 1167 379 1132 369 1097 390Z" fill="var(--wp-light)"/>
      <path d="M966 739 965 668 970 529 1020 451 1132 370 1255 407 1170 421 1117 434 1097 438 1046 470 994 508 995 544 1108 712 1106 818 1173 936H1141Z" fill="var(--wp-light)"/>
      <path d="M1040 537 1097 438 1115 433 1149 442 1209 477 1217 489 1430 714 1418 656 1494 734 1356 837 1216 936H1189L1149 828 1108 708 1078 612 1091 526 1074 603Z" fill="var(--wp-light)"/>
      <path d="M1208 498 1415 712 1331 801 1345 836Z" fill="var(--wp-dark)"/>
      <path d="M1331 801 1415 712 1454 753 1345 836Z" fill="var(--wp-accent)"/>
      <path d="M1115 433 1118 436 1149 488 1237 646 1291 740 1277 741 1253 701 1169 547 1127 464Z" fill="var(--wp-dark)"/>
      <path d="M996 544 1044 478 1026 588Z M996 549 1017 660 1043 795 1003 750Z M719 936 785 847 906 717 941 684 965 666 965 693 919 755 805 936Z M990 771 1105 936H1007L1002 849Z" fill="var(--wp-accent)"/>
      <path d="M1070 315 1084 269 1087 310Z M1031 328 1039 322 1034 341Z" fill="var(--wp-light)"/>
      <path d="M1085 257 1114 307 1091 309 1085 278Z" fill="var(--wp-accent)"/>
      <path d="M887 158 919 104 1012 113 1090 180 1115 221 1100 250 1085 258 1069 316 1031 356 988 377 952 308 932 297 902 273 909 310 874 252 876 214 882 173Z" fill="var(--wp-dark)" class="wp-rim"/>
      <path d="M953 290 959 281 957 270 943 230 968 165 1007 178 1048 215 1043 274 1039 313 1005.5 338 978 316Z" fill="var(--wp-light)"/>
      <path d="M1089 203 1100 195 1105 192.5 1112 208 1116 220 1109 236 1100 249.5 1085 257Z" fill="var(--wp-light)"/>
      <path d="M1088 222 1092 213 1097 208 1103 203.5 1106 204.5 1107 210 1104 205 1102 205 1095 211Z" fill="var(--wp-accent)"/>
      <path d="M959 147 1008 191 1043 219 1006 194 973 169Z M1014 134 1032 156 1043 182 1043 219 1038 193 1028 160Z" fill="var(--wp-dark)"/>
      <path d="M945 84 934 78 926 72 909 53 919 41 933 29 948 18 960 17 986 18 989 29 991 64 989 64 987 47 980 21 962 30 942 45 946 58 955 79 985 65 1008 59 1027 55 1043 54 1061 54 1082 59 1095 66 1110 76 1122 86 1139 103 1155 125 1193 177 1236 232 1169 200 1099 180 1090 181 1090 216 1085 257 1078 291 1070 315 1063 335 1045 371 1062 345 1089 334 1141 323 1052 387 1045 426 1019 452 996 493 977 520 969 530 944 553 918 539 907 591 898 640 889 707 840 744 853 669 862 619 870 582 883 538 929 505 958 486 1014 429 1028 372 1011 366 1032 355 1040 305 1043 274 1044 219 1043 182 1032 156 1014 134 1024 150 1032 172 1039 196 1043 218 1027 207 991 176 959 147 973 165 977 210 981 260 947 233 970 279 956 271 934 258 934 272 919 252 908 233 899 211 892 191 887 169 888 158 894 142 902 127 911 113 920 101 928 94Z" fill="var(--wp-accent)"/>
      <path d="M975 207 990 198.5 1006.5 192.3 995 198.5 976 211.5Z" fill="var(--wp-accent)"/>
      <path d="M1041.69 218.19 1038.44 219.94 1023.69 219.94 1022.44 220.69 1022.44 219.06 1025.81 217.69 1024.44 217.06 1015.44 221.94 1006.44 225.06 995.19 231.19 994.94 233.44 991.19 238.19 989.06 243.56 990.56 243.94 1000.44 238.06 1001.94 239.56 1002.06 242.56 1007.19 253.81 1010.69 258.31 1009.94 259.94 1010.69 260.81 1020.94 253.56 1023.06 247.19 1023.06 242.56 1024.06 241.19 1024.06 230.81 1023.31 229.31 1028.56 226.06 1030.81 226.44 1030.94 230.44 1029.94 231.81 1029.94 236.44 1028.94 237.81 1029.69 239.81 1032.94 234.56 1033.06 232.56 1037.06 224.56 1042.81 219.69Z" fill="var(--wp-accent)"/>
      <path d="M1025.81 227.31 1022.81 226.94 1016.44 229.06 1003.44 235.94 997.44 238.06 996.19 239.56 999.31 238.06 1001.56 238.19 1003.06 244.56 1005.19 245.06 1017.56 239.06 1022.56 237.94 1024.06 236.19 1023.06 228.69Z" fill="var(--wp-dark)"/>
      <path d="M988 231 993 226.3 1003.7 220.8 1000.7 223.2 994.7 225.9Z M989.7 308.9 993.8 307 992.5 308.6Z" fill="var(--wp-accent)"/>
      <path d="M1090 178 1101 176 1099 180 1168 243 1204 313 1164 264 1116 221 1106 193 1103 194 1090 203Z" fill="var(--wp-dark)"/>
      </g>
      <g transform="translate(25 29) scale(.47)">
      <g data-form="isometric-cube" stroke="var(--wp-dark)" stroke-width="1.25" stroke-linejoin="round">
<path d="M0 0 36 20.785 0 41.569 -36 20.785Z" fill="var(--wp-light)"/>
<path d="M-36 20.785 0 41.569 0 83.138 -36 62.354Z" fill="var(--wp-dark)"/>
<path d="M0 41.569 36 20.785 36 62.354 0 83.138Z" fill="var(--wp-accent)"/>
<path d="M0 0 36 20.785 36 62.354 0 83.138 -36 62.354 -36 20.785Z" fill="none" stroke="var(--wp-rim)" stroke-width="1.1"/></g>
      <path d="M-36 20.785V62.354L0 83.138" stroke="var(--wp-light)" stroke-width="1.35" fill="none"/>
      </g>
      <path d="M183 33h6v6h-6Z M192 24h6v6h-6Z M201 15h6v6h-6Z" fill="var(--wp-accent)"/>
      </g>`,
  emerald: `
      <g style="--wp-accent:var(--sig);--wp-light:var(--em-light);--wp-dark:var(--em-dark);--wp-rim:var(--em-rim);--wp-rule:var(--em-dark);--wp-facet:var(--em-facet);--wp-lid:color-mix(in srgb,var(--em-light),var(--sig) 8%);--wp-redshade:color-mix(in srgb,var(--sig),var(--em-dark) 16%);--sculpt-lit:var(--em-light);--sculpt-front:var(--em-light);--sculpt-slab:var(--paper);--sculpt-shadow:var(--em-dark);--sculpt-face:var(--em-dark);--sculpt-wedge:var(--em-dark);--sculpt-edge:var(--em-dark);--sculpt-face-outline:var(--em-rim);--sculpt-wedge-outline:var(--em-rim);--sculpt-cube-stroke:3.2;">
      <path d="M0 0H216L76 90H0Z M142 90 216 34V90Z" fill="var(--sig)"/>
      <path d="M0 90V64L88 0H156L38 90Z M136 90 216 24V46L164 90Z" class="em-dark"/>
      <path d="M40 90 194 0H202L48 90Z" fill="var(--paper)"/>
      <path fill="var(--paper)" d="M0 0H48L0 44Z"/>
      <path fill="url(#print-hatch-emerald)" d="M0 0H48L0 44Z"/>
      <g transform="translate(154 20) scale(0.21)">
        <line x1="67" y1="-67" x2="110" y2="-110" stroke="var(--sig)" stroke-width="10"/>
        <circle cx="0" cy="0" r="94" fill="var(--sig)" stroke="var(--em-light)" stroke-width="5"/>
        <line x1="-67" y1="67" x2="67" y2="-67" stroke="var(--paper)" stroke-width="14"/>
        <line x1="-67" y1="67" x2="-155" y2="155" stroke="var(--em-light)" stroke-width="7"/>
      </g>
      <g transform="translate(15 -22) scale(0.188)">
        <g stroke-linejoin="miter"><g><polygon points="460.5,161.5 664,253.5 460.5,365.5 266.5,253.5" fill="var(--sculpt-lit)" stroke="var(--sculpt-edge)" stroke-width="var(--sculpt-cube-stroke)" /><polygon points="460.5,161.5 367.86,205.43 439.93,242.04 534.25,194.84" fill="var(--sig)" /><polygon points="460.5,365.5 664,253.5 664,452.5 460.5,571" fill="var(--sculpt-shadow)" stroke="var(--sculpt-edge)" stroke-width="var(--sculpt-cube-stroke)" /><polygon points="266.5,253.5 460.5,365.5 460.5,571 266.5,467.5" fill="var(--sculpt-front)" stroke="var(--sculpt-edge)" stroke-width="var(--sculpt-cube-stroke)" /><g fill="var(--sculpt-face)" stroke="var(--sculpt-face-outline)" stroke-width="1.1"><polygon points="298.36,323.19 343.3,348.66 343.3,391.31 298.36,366.24" /><polygon points="387.42,373.66 430.74,398.21 430.74,440.09 387.42,415.92" /><polygon points="343.3,391.31 387.42,415.92 387.42,440.22 407.01,451.05 407.01,514.18 387.42,503.62 387.42,478.26 343.3,454.22 343.3,479.82 323.18,468.96 323.18,404.71 343.3,415.84" /></g></g></g>
      </g>
      </g>`,
  purple: `
      <g style="--wp-accent:var(--sig);--wp-light:var(--em-light);--wp-dark:var(--em-dark);--wp-rim:var(--em-rim);--wp-rule:var(--em-dark);--wp-facet:var(--em-facet);--wp-lid:color-mix(in srgb,var(--em-light),var(--sig) 8%);--wp-redshade:color-mix(in srgb,var(--sig),var(--em-dark) 16%);--sculpt-lit:var(--em-light);--sculpt-front:var(--em-light);--sculpt-slab:var(--paper);--sculpt-shadow:var(--em-dark);--sculpt-face:var(--em-dark);--sculpt-wedge:var(--em-dark);--sculpt-edge:var(--em-dark);--sculpt-face-outline:var(--em-rim);--sculpt-wedge-outline:var(--em-rim);--sculpt-cube-stroke:3.2;">
      <path d="M0 0H216L84 90H0Z M148 90 216 40V90Z" fill="var(--sig)"/>
      <path d="M0 90V60L98 0H168L40 90Z M138 90 216 32V56L170 90Z" class="em-dark"/>
      <path d="M42 90 190 0H216V18L94 90Z" fill="var(--paper)"/>
      <path d="M138 90 216 44V62L168 90Z" class="em-dark"/>
      <path fill="var(--paper)" d="M0 0H48L0 44Z"/>
      <path fill="url(#print-hatch-purple)" d="M0 0H48L0 44Z"/>
      <g transform="translate(24 14) scale(0.194)">
        <g>
      <g><line x1="663.9" y1="200.5" x2="818.4" y2="45.9" stroke="var(--sig)" stroke-width="4.24" stroke-linecap="butt" />
      <circle cx="734.4" cy="129.4" r="78.0" fill="var(--sig)" />
      <line x1="679.0" y1="184.9" x2="789.9" y2="74.0" stroke="var(--paper)" stroke-width="8.13" stroke-linecap="butt" /></g>
      <g><path d="M792.5 162.1 L822.3 178.4 L792.5 194.7 L761.8 178.4 Z" fill="var(--wp-light)" stroke="var(--sculpt-edge)" stroke-width="1.94" stroke-linejoin="round" />
      <path d="M761.8 178.4 L792.5 194.7 L792.5 230.2 L761.8 213.9 Z" fill="var(--wp-light)" stroke="var(--sculpt-edge)" stroke-width="1.94" stroke-linejoin="round" />
      <path d="M792.5 194.7 L822.3 178.4 L822.3 213.9 L792.5 230.2 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.94" stroke-linejoin="round" /></g>
    </g>

      </g>
      <g transform="translate(-4 -23) scale(0.194)">
        <g>
      <path d="M401.8 316.6 L707.1 316.6 L707.1 463.5 L553.5 549.9 L401.8 463.5 Z" fill="var(--sculpt-wedge)" />
      <path d="M444.0 353.1 L464.2 342.6 L470.0 346.4 L449.8 357.0 Z" fill="var(--sig)" />
      <path d="M442.1 355.0 L449.8 358.9 L449.8 390.6 L442.1 390.6 Z" fill="var(--sig)" />
      <path d="M641.8 346.4 L648.5 342.6 L665.8 352.2 L659.1 357.0 Z" fill="var(--sig)" />
      <path d="M670.6 328.2 L678.3 324.3 L678.3 370.4 L670.6 366.6 Z" fill="var(--sig)" />
      <path d="M471.9 348.3 L521.8 376.2 L521.8 386.7 L471.9 358.9 Z" fill="var(--wp-light)" />
      <path d="M471.9 358.9 L521.8 386.7 L521.8 398.2 L471.9 370.4 Z" fill="#151318" />
      <path d="M471.9 370.4 L521.8 398.2 L521.8 429.0 L471.9 400.2 Z" fill="var(--wp-lid)" />
      <path d="M480.5 385.8 L490.1 390.6 L490.1 397.3 L480.5 392.5 Z" fill="var(--sig)" opacity="0.18" />
      <path d="M504.5 399.2 L514.1 404.0 L514.1 410.7 L504.5 405.9 Z" fill="var(--sig)" opacity="0.18" />
      <path d="M480.5 374.2 L490.1 380.0 L490.1 390.6 L480.5 385.8 Z" fill="#151318" />
      <path d="M504.5 387.7 L514.1 393.4 L514.1 404.0 L504.5 399.2 Z" fill="#151318" />
      <path d="M588.0 376.2 L622.6 357.0 L622.6 398.2 L588.0 418.4 Z" fill="var(--wp-light)" />
      <path d="M401.8 419.4 L436.4 400.2 L436.4 408.8 L418.1 419.4 L436.4 429.9 L436.4 439.5 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M440.2 395.4 L447.9 390.6 L522.8 433.8 L514.1 438.6 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M517.0 484.6 L525.6 479.8 L553.5 496.2 L583.2 479.8 L590.9 484.6 L553.5 506.7 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M585.2 436.6 L592.8 440.5 L592.8 482.7 L585.2 477.9 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M587.1 433.8 L661.0 390.6 L668.7 395.4 L593.8 438.6 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M672.5 400.2 L707.1 419.4 L672.5 438.6 L672.5 429.0 L690.8 419.4 L672.5 408.8 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.32" stroke-linejoin="round" />
      <path d="M400.8 420.3 L438.3 441.4 L438.3 398.2 L514.1 440.5 L514.1 485.6 L553.5 508.6 L553.5 549.9 L400.8 463.5 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.77" stroke-linejoin="round" />
      <path d="M553.5 508.6 L592.8 485.6 L592.8 440.5 L668.7 397.3 L668.7 441.4 L707.1 419.4 L707.1 463.5 L553.5 549.9 Z" fill="var(--wp-dark)" stroke="var(--sculpt-edge)" stroke-width="1.77" stroke-linejoin="round" />
    </g>

        <g><g>
      <path d="M554.4 147.7 L707.1 223.5 L553.5 309.9 L400.8 223.5 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.77" stroke-linejoin="round" />
      <path d="M400.8 223.5 L553.5 309.9 L553.5 438.6 L524.7 422.2 L524.7 374.2 L429.6 321.4 L429.6 370.4 L400.8 355.0 Z" fill="var(--sig)" stroke="var(--sculpt-edge)" stroke-width="1.77" stroke-linejoin="round" />
      <path d="M553.5 309.9 L707.1 223.5 L707.1 355.0 L678.3 370.4 L678.3 322.4 L583.2 375.2 L583.2 422.2 L553.5 438.6 Z" fill="var(--wp-dark)" stroke="var(--sculpt-edge)" stroke-width="1.77" stroke-linejoin="round" /></g>
    </g>

      </g>
      </g>`,
  vermilion: `
      <g style="--wp-accent:var(--sig);--wp-light:var(--em-light);--wp-dark:var(--em-dark);--wp-rim:var(--em-rim);--wp-rule:var(--em-dark);--wp-facet:var(--em-facet);--wp-lid:color-mix(in srgb,var(--em-light),var(--sig) 8%);--wp-redshade:color-mix(in srgb,var(--sig),var(--em-dark) 16%);--sculpt-lit:var(--em-light);--sculpt-front:var(--em-light);--sculpt-slab:var(--paper);--sculpt-shadow:var(--em-dark);--sculpt-face:var(--em-dark);--sculpt-wedge:var(--em-dark);--sculpt-edge:var(--em-dark);--sculpt-face-outline:var(--em-rim);--sculpt-wedge-outline:var(--em-rim);--sculpt-cube-stroke:3.2;">
      <path d="M0 0H216L80 90H0Z M148 90 216 40V90Z" fill="var(--sig)"/>
      <path d="M0 90V66L86 0H140L24 90Z M148 90 216 34V90Z" class="em-dark"/>
      <path d="M138 90 216 26V42L158 90Z" fill="var(--paper)" opacity=".88"/>
      <path fill="var(--paper)" d="M0 0H48L0 44Z"/>
      <path fill="url(#print-hatch-vermilion)" d="M0 0H48L0 44Z"/>
      <g transform="translate(32 -14) scale(0.172)">
        <g>
    <polygon points="704.996,566.719 426.423,594.120 426.423,229.767 704.996,155.687" fill="var(--wp-accent)" />
    <g>
    <polygon points="426.423,232.369 645.209,572.600 644.970,548.737 462.318,259.639" fill="var(--wp-light)" />
    <polygon points="506.390,312.464 522.531,337.247 527.928,336.128 511.711,311.295" fill="var(--wp-light)" />
    <polygon points="549.951,379.349 572.369,413.771 578.006,412.813 555.480,378.318" fill="var(--wp-light)" />
    <polygon points="606.828,466.681 627.050,497.731 632.957,496.959 612.634,465.839" fill="var(--wp-light)" />
    </g>
  </g>

        <g>
    <polygon points="362.170,354.441 426.423,385.918 426.423,333.868 362.170,298.508" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,354.441 299.697,367.868 299.697,313.592 362.170,298.508" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,410.373 426.423,437.968 426.423,385.918 362.170,354.441" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,410.373 299.697,422.145 299.697,367.868 362.170,354.441" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,466.305 426.423,490.019 426.423,437.968 362.170,410.373" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,466.305 299.697,476.421 299.697,422.145 362.170,410.373" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,522.237 426.423,542.069 426.423,490.019 362.170,466.305" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,522.237 299.697,530.697 299.697,476.421 362.170,466.305" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,607.814 426.423,621.707 426.423,542.069 362.170,522.237" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="362.170,607.814 299.697,613.740 299.697,530.697 362.170,522.237" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="428.573,167.091 362.170,186.644 426.423,229.767 489.961,212.870" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="428.573,167.091 362.170,186.644 362.170,130.712 428.573,109.399" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="499.292,146.267 428.573,167.091 489.961,212.870 557.324,194.956" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="499.292,146.267 428.573,167.091 428.573,109.399 499.292,86.700" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="574.761,124.045 499.292,146.267 557.324,194.956 628.869,175.931" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="574.761,124.045 499.292,146.267 499.292,86.700 574.761,62.478" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="655.475,100.278 574.761,124.045 628.869,175.931 704.996,155.687" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="655.475,100.278 574.761,124.045 574.761,62.478 655.475,36.571" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,74.800 786.162,134.103 786.162,73.441 742.000,8.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,74.800 655.475,100.278 655.475,36.571 742.000,8.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,140.800 786.162,194.765 786.162,134.103 742.000,74.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,140.800 655.475,163.985 655.475,100.278 742.000,74.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,206.800 786.162,255.427 786.162,194.765 742.000,140.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,206.800 655.475,227.691 655.475,163.985 742.000,140.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,272.800 786.162,316.088 786.162,255.427 742.000,206.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,272.800 655.475,291.398 655.475,227.691 742.000,206.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,338.800 786.162,376.750 786.162,316.088 742.000,272.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,338.800 655.475,355.104 655.475,291.398 742.000,272.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,404.800 786.162,437.412 786.162,376.750 742.000,338.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,404.800 655.475,418.811 655.475,355.104 742.000,338.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,470.800 786.162,498.073 786.162,437.412 742.000,404.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,470.800 655.475,482.517 655.475,418.811 742.000,404.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,536.800 786.162,558.735 786.162,498.073 742.000,470.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
    <polygon points="742.000,536.800 655.475,546.224 655.475,482.517 742.000,470.800" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="4.2" stroke-linejoin="bevel" />
  </g>

        <g>
    <polygon points="248.800,635.027 487.446,628.039 487.446,668.300 248.800,668.300" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="767.200,619.847 767.200,668.300 487.446,668.300 487.446,628.039" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="767.200,619.847 767.200,668.300 868.000,668.300 868.000,634.102" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="374.088,606.532 374.088,634.669 256.000,637.942 256.000,611.371" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="624.599,596.265 624.599,627.724 374.088,634.669 374.088,606.532" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="744.400,591.356 744.400,624.402 624.599,627.724 624.599,596.265" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="744.400,591.356 744.400,624.402 844.107,637.076 844.107,610.091" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="324.518,589.243 324.518,612.111 264.400,614.471 264.400,592.268" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="515.151,579.654 515.151,604.624 324.518,612.111 324.518,589.243" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="733.600,568.665 733.600,596.046 515.151,604.624 515.151,579.654" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="733.600,568.665 733.600,596.046 818.236,610.923 818.236,587.723" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="401.290,569.226 401.290,589.018 271.600,595.322 271.600,576.725" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="616.219,556.799 616.219,578.569 401.290,589.018 401.290,569.226" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="721.600,550.705 721.600,573.447 616.219,578.569 616.219,556.799" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="721.600,550.705 721.600,573.447 793.720,588.733 793.720,568.887" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="501.511,548.400 501.511,567.115 406.000,572.481 406.000,554.560" fill="var(--wp-accent)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="736.000,533.274 736.000,553.941 501.511,567.115 501.511,548.400" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
    <polygon points="736.000,533.274 736.000,553.941 794.892,568.830 794.892,550.369" fill="var(--wp-dark)" stroke="var(--em-light)" stroke-width="3.6" stroke-linejoin="bevel" />
  </g>

      </g>
      <g transform="translate(-8 -4) scale(0.165)">
        <g>
    <g transform="translate(421 48) scale(1.08)"><g>
      <path d="M0 0 20 11.55 0 23.1 -20 11.55Z" fill="var(--wp-dark)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M-20 11.55 0 23.1V46.2L-20 34.65Z" fill="var(--sig)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M0 23.1 20 11.55V34.65L0 46.2Z" fill="var(--wp-light)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
    </g></g>
    <g transform="translate(382 78) scale(0.77)"><g>
      <path d="M0 0 20 11.55 0 23.1 -20 11.55Z" fill="var(--sig)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M-20 11.55 0 23.1V46.2L-20 34.65Z" fill="var(--wp-dark)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M0 23.1 20 11.55V34.65L0 46.2Z" fill="var(--wp-light)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
    </g></g>
    <g transform="translate(314 247) scale(0.98)"><g>
      <path d="M0 0 20 11.55 0 23.1 -20 11.55Z" fill="var(--wp-light)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M-20 11.55 0 23.1V46.2L-20 34.65Z" fill="var(--wp-dark)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M0 23.1 20 11.55V34.65L0 46.2Z" fill="var(--sig)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
    </g></g>
    <g transform="translate(249 308) scale(0.63)"><g>
      <path d="M0 0 20 11.55 0 23.1 -20 11.55Z" fill="var(--sig)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M-20 11.55 0 23.1V46.2L-20 34.65Z" fill="var(--wp-dark)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M0 23.1 20 11.55V34.65L0 46.2Z" fill="var(--wp-light)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
    </g></g>
    <g transform="translate(206 351) scale(0.4)"><g>
      <path d="M0 0 20 11.55 0 23.1 -20 11.55Z" fill="var(--wp-dark)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M-20 11.55 0 23.1V46.2L-20 34.65Z" fill="var(--sig)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
      <path d="M0 23.1 20 11.55V34.65L0 46.2Z" fill="var(--wp-light)" stroke="var(--em-dark)" stroke-width="2.2" stroke-linejoin="bevel" />
    </g></g>
  </g>

      </g>
      </g>`,
  ochre: `
      <g style="--wp-accent:var(--sig);--wp-light:var(--em-light);--wp-dark:var(--em-dark);--wp-rim:var(--em-rim);--wp-rule:var(--em-dark);--wp-facet:var(--em-facet);--wp-lid:color-mix(in srgb,var(--em-light),var(--sig) 8%);--wp-redshade:color-mix(in srgb,var(--sig),var(--em-dark) 16%);--sculpt-lit:var(--em-light);--sculpt-front:var(--em-light);--sculpt-slab:var(--paper);--sculpt-shadow:var(--em-dark);--sculpt-face:var(--em-dark);--sculpt-wedge:var(--em-dark);--sculpt-edge:var(--em-dark);--sculpt-face-outline:var(--em-rim);--sculpt-wedge-outline:var(--em-rim);--sculpt-cube-stroke:3.2;">
      <path d="M0 0H216L76 90H0Z M142 90 216 34V90Z" fill="var(--sig)"/>
      <path d="M0 90V64L88 0H156L36 90Z M136 90 216 24V90Z" class="em-dark"/>
      <path d="M40 90 194 0H202L48 90Z" fill="var(--paper)"/>
      <path fill="var(--paper)" d="M0 0H48L0 44Z"/>
      <path fill="url(#print-hatch-ochre)" d="M0 0H48L0 44Z"/>
      <path d="M42 90V84H180L188 90Z" fill="var(--sig)" stroke="var(--em-light)" stroke-width=".85"/>
      <g transform="translate(22 -4) scale(0.166)">
        <g>
    <g>
    <circle cx="700" cy="148" r="102" fill="var(--sig)" />
    <path d="M627 221 773 75" fill="none" stroke="var(--paper)" stroke-width="8" />
    </g>
  </g>

        <g>
    <g>
    <g fill="var(--wp-dark)" stroke="var(--wp-light)" stroke-width="6.0">
      <path d="M616 151 704 208V421L616 364Z" />
      <path d="M424 419 616 364 704 421 512 476Z" />
    </g>
    <g transform="matrix(24 -6.875 0 26.625 424 206)">
      <path d="M0 0H8V8H0Z" fill="var(--wp-light)" />
      <path d="M0 0H1V1H2.5V0H4V2H5V1H7V0H8V5H7V8H6V6H5V5H3V6H2V8H1V5H0Z" fill="var(--sig)" />
      <path d="M.5 2.75h2.25v1.4H.5Z M5 2.75h2.5v1.4H5Z" fill="var(--blaze-eye)" />
      <path d="M.5 2.75h2.25l-.14 .16H.65Z M5 2.75h2.5l-.15 .16h-2.2Z" fill="var(--wp-light)" />
    </g>
    </g>
  </g>

        <g>
      <g transform="translate(532 46)"><g>
        <path d="M0 0 -21 12.124v83l21 12.124 21 -12.124v-83Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -21 12.124v83L0 83Z" fill="var(--sig)" />
        <path d="M0 0 21 12.124v83L0 83Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 83l21 12.124 -21 12.124 -21 -12.124Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
      <g transform="translate(390 139)"><g>
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)" />
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
      <g transform="translate(350 386)"><g>
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)" />
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
      <g transform="translate(535 482)"><g>
        <path d="M0 0 -20 11.547v52l20 11.547 20 -11.547v-52Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -20 11.547v52L0 52Z" fill="var(--sig)" />
        <path d="M0 0 20 11.547v52L0 52Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 52l20 11.547 -20 11.547 -20 -11.547Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
      <g transform="translate(747 172)"><g>
        <path d="M0 0 -25 14.434v109l25 14.434 25 -14.434v-109Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -25 14.434v109L0 109Z" fill="var(--sig)" />
        <path d="M0 0 25 14.434v109L0 109Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 109l25 14.434 -25 14.434 -25 -14.434Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
      <g transform="translate(749 398)"><g>
        <path d="M0 0 -24 13.856v107l24 13.856 24 -13.856v-107Z" fill="none" stroke="var(--wp-light)" stroke-width="5.2" />
        <path d="M0 0 -24 13.856v107L0 107Z" fill="var(--sig)" />
        <path d="M0 0 24 13.856v107L0 107Z" fill="var(--wp-dark)" stroke="var(--wp-rim)" />
        <path d="M0 107l24 13.856 -24 13.856 -24 -13.856Z" fill="var(--wp-light)" stroke="var(--sig)" />
      </g></g>
  </g>

      </g>
      </g>`
};
export function themePrint(family: ThemeFamily, darkMode: boolean): string {
  const mode = darkMode ? 'oled' : 'paper';
  const [paper, ink, sig] = THEMES[family][mode];
  return `<svg class="st-print" viewBox="0 0 216 90" data-print="${family}" data-mode="${mode}" aria-hidden="true"
    style="--paper:${paper};--ink:${ink};--sig:${sig};">
    <defs><pattern id="print-hatch-${family}" width="6" height="6" patternUnits="userSpaceOnUse"><path d="M-1 1 1 -1 M-1 7 7 -1 M5 7 7 5" stroke="var(--ink)" stroke-width=".8" fill="none"/></pattern></defs>
    <rect width="216" height="90" fill="var(--paper)"/>${themeEmblems[family]}
  </svg>`;
}
