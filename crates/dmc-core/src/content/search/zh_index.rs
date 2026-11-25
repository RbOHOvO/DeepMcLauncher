//! 内置社区常用模组译名与 SQLite 本地反查。

use crate::error::DmcResult;
use crate::storage::{AppDb, ZhModRecord, ZhModSearchHit};

// 手工整理项目名称与公开百科编号，仅收录名称、别名和标识。
const RECORDS: &[(&str, i64, &str, &str, &str)] = &[
    ("create", 2021, "Create", "机械动力", "jxdl 齿轮"),
    ("sodium", 2785, "Sodium", "钠", "na 渲染优化"),
    ("iris", 3697, "Iris Shaders", "虹膜光影", "hmgy iris"),
    ("lithium", 2292, "Lithium", "锂", "li 逻辑优化"),
    ("embeddium", 12028, "Embeddium", "嵌入体", "qrt 铷"),
    ("rubidium", 5608, "Rubidium", "铷", "ru forge钠"),
    (
        "ftb-ultimine",
        3004,
        "FTB Ultimine",
        "连锁破坏",
        "lscj 连锁采集",
    ),
    (
        "veinmining",
        5616,
        "Vein Mining",
        "连锁采集",
        "lscj 连锁挖矿",
    ),
    ("jei", 459, "JEI", "JEI 物品管理器", "wpglq jei 合成表"),
    (
        "roughly-enough-items",
        1674,
        "REI",
        "REI 物品管理器",
        "wpglq rei",
    ),
    ("emi", 6630, "EMI", "EMI 物品管理器", "wpglq emi"),
    (
        "fabric-api",
        3124,
        "Fabric API",
        "Fabric API",
        "fabricapi 布料前置",
    ),
    (
        "qsl",
        6788,
        "Quilt Standard Libraries",
        "Quilt 标准库",
        "bzk qsl qfapi",
    ),
    ("modmenu", 1675, "Mod Menu", "模组菜单", "mzcd modmenu"),
    (
        "the-twilight-forest",
        61,
        "The Twilight Forest",
        "暮色森林",
        "mssl 暮色",
    ),
    ("botania", 332, "Botania", "植物魔法", "zwmf 花"),
    ("ae2", 260, "Applied Energistics 2", "应用能源2", "yyny ae2"),
    ("mekanism", 187, "Mekanism", "通用机械", "tyjx mek"),
    (
        "farmers-delight",
        2820,
        "Farmer's Delight",
        "农夫乐事",
        "nfls",
    ),
    ("appleskin", 744, "AppleSkin", "苹果皮", "pgp 饱食度"),
    ("jade", 3482, "Jade", "玉", "yu 方块信息"),
    ("journeymap", 198, "JourneyMap", "旅行地图", "lxdt jm"),
    (
        "xaeros-minimap",
        1701,
        "Xaero's Minimap",
        "Xaero 的小地图",
        "xdt xaero小地图",
    ),
    ("litematica", 2261, "Litematica", "投影", "ty 蓝图"),
    (
        "cloth-config",
        2346,
        "Cloth Config API",
        "布料配置",
        "blpz 配置前置",
    ),
    (
        "architectury-api",
        3434,
        "Architectury API",
        "Architectury API",
        "arch 跨加载器",
    ),
    ("geckolib", 3232, "GeckoLib", "壁虎动画库", "bhdhk gecko"),
    ("curios", 2029, "Curios API", "饰品栏", "spl 饰品"),
    (
        "entityculling",
        3629,
        "Entity Culling",
        "实体渲染优化",
        "strryh 实体剔除",
    ),
    ("spark", 4073, "spark", "火花", "hh xnfx 性能分析器"),
    (
        "mouse-tweaks",
        1162,
        "Mouse Tweaks",
        "鼠标手势",
        "sbss 鼠标调整",
    ),
    (
        "irons-spells-n-spellbooks",
        10175,
        "Iron's Spells 'n Spellbooks",
        "铁魔法",
        "tmf 法术书",
    ),
    ("krypton", 3399, "Krypton", "氪", "ke 网络优化"),
    (
        "ferrite-core",
        3888,
        "FerriteCore",
        "铁氧体核心",
        "tythx 内存优化",
    ),
    (
        "immediatelyfast",
        7948,
        "ImmediatelyFast",
        "极速渲染",
        "jsrr 即刻优化",
    ),
    (
        "modernfix",
        8714,
        "ModernFix",
        "现代化修复",
        "xdhxf modernfix",
    ),
    ("noisium", 12724, "Noisium", "噪声优化", "zsyh 世界生成优化"),
    ("c2me-fabric", 3511, "C2ME", "区块并行优化", "qkbx c2me"),
    ("indium", 3413, "Indium", "铟", "yin 钠兼容"),
    ("malilib", 2298, "MaLiLib", "MaLiLib 前置库", "qzk 投影前置"),
    ("wthit", 3471, "WTHIT", "高亮信息扩展", "glxx 方块信息"),
    ("betterf3", 3525, "BetterF3", "更好的 F3", "ghd 调试屏幕"),
    (
        "sodium-extra",
        3701,
        "Sodium Extra",
        "钠：扩展",
        "nkz 钠扩展",
    ),
    (
        "reeses-sodium-options",
        4905,
        "Reese's Sodium Options",
        "Reese 的钠视频界面",
        "spjm 钠界面",
    ),
    ("balm", 4485, "Balm", "Balm 前置库", "qzk balm"),
    ("chunky", 6239, "Chunky", "区块预生成", "qkysc 预生成"),
];

/// 返回随程序分发的中文词典快照。
pub fn builtin_zh_mod_records() -> Vec<ZhModRecord> {
    RECORDS
        .iter()
        .map(|&(slug, id, en, zh, aliases)| ZhModRecord {
            modrinth_slug: Some(slug.into()),
            curseforge_id: None,
            mcmod_id: Some(id),
            en_name: en.into(),
            zh_name: zh.into(),
            aliases: format!("{aliases} {slug}"),
            updated_at: "2026-11-25T00:00:00Z".into(),
        })
        .collect()
}

/// 在空词典上灌入内置记录，返回写入条数。
pub fn seed_builtin_zh_index(db: &AppDb) -> DmcResult<usize> {
    if db.zh_mod_count()? != 0 {
        return Ok(0);
    }
    db.upsert_zh_mod_batch(&builtin_zh_mod_records())
}

/// 拼出双语标题，中文缺失或与原标题相同时直接保留原标题。
pub fn format_bilingual_title(zh_name: Option<&str>, en_name: &str) -> String {
    match zh_name.map(str::trim) {
        Some(zh) if !zh.is_empty() && !zh.eq_ignore_ascii_case(en_name) => {
            format!("{zh} ({en_name})")
        }
        _ => en_name.to_owned(),
    }
}

/// 从 MC 百科编号构造模组详情页链接。
pub fn mcmod_url(mcmod_id: i64) -> String {
    format!("https://www.mcmod.cn/class/{mcmod_id}.html")
}

/// 复用数据库的三元组索引与短词回退查询。
pub fn search_zh_local(db: &AppDb, query: &str, limit: usize) -> DmcResult<Vec<ZhModSearchHit>> {
    db.search_zh_mods(query, limit)
}

/// 检测统一汉字、兼容汉字与补充平面的扩展汉字。
pub fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{2a6df}' | '\u{2a700}'..='\u{2ee5f}'
            | '\u{2f800}'..='\u{2fa1f}' | '\u{30000}'..='\u{3347f}'
        )
    })
}
