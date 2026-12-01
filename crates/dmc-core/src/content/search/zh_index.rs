//! 市场搜索先按内置快照摘要升级译名，再按项目标识批量补全标题与百科链接。
//! 图标 URL 在词典查询之前脱敏，无标识或无译名的项目同样遵守此出口约束。

use std::sync::LazyLock;

use sha2::{Digest, Sha256};

use crate::error::DmcResult;
use crate::net::client::redact_url_userinfo;
use crate::storage::{AppDb, ZhModRecord, ZhModSearchHit};

use super::curseforge::parse_curseforge_id;
use super::ContentSearchHit;

type BuiltinZhRecord = (
    Option<&'static str>,
    Option<i64>,
    Option<i64>,
    &'static str,
    &'static str,
    &'static str,
);

// 手工整理项目名称、公开百科编号与已核验的 CurseForge 项目编号，仅收录名称、别名和标识。
#[rustfmt::skip]
const RECORDS: &[BuiltinZhRecord] = &[
    (Some("create"), Some(328085), Some(2021), "Create", "机械动力", "jxdl 齿轮"),
    (Some("sodium"), Some(394468), Some(2785), "Sodium", "钠", "na 渲染优化"),
    (Some("iris"), Some(455508), Some(3697), "Iris Shaders", "虹膜光影", "hmgy iris"),
    (Some("lithium"), Some(360438), Some(2292), "Lithium", "锂", "li 逻辑优化"),
    (Some("embeddium"), Some(908741), Some(12028), "Embeddium", "嵌入体", "qrt 铷"),
    (Some("rubidium"), Some(574856), Some(5608), "Rubidium", "铷", "ru forge钠"),
    (Some("ftb-ultimine"), Some(386134), Some(3004), "FTB Ultimine", "连锁破坏", "lscj 连锁采集"),
    (Some("veinmining"), None, Some(5616), "Vein Mining", "连锁采集", "lscj 连锁挖矿"),
    (Some("jei"), Some(238222), Some(459), "JEI", "JEI 物品管理器", "wpglq jei 合成表"),
    (Some("roughly-enough-items"), Some(310111), Some(1674), "REI", "REI 物品管理器", "wpglq rei"),
    (Some("emi"), Some(580555), Some(6630), "EMI", "EMI 物品管理器", "wpglq emi"),
    (Some("fabric-api"), Some(306612), Some(3124), "Fabric API", "Fabric API", "fabricapi 布料前置"),
    (Some("qsl"), None, Some(6788), "Quilt Standard Libraries", "Quilt 标准库", "bzk qsl qfapi"),
    (Some("modmenu"), Some(308702), Some(1675), "Mod Menu", "模组菜单", "mzcd modmenu"),
    (Some("the-twilight-forest"), Some(227639), Some(61), "The Twilight Forest", "暮色森林", "mssl 暮色"),
    (Some("botania"), Some(225643), Some(332), "Botania", "植物魔法", "zwmf 花"),
    (Some("ae2"), Some(223794), Some(260), "Applied Energistics 2", "应用能源2", "yyny ae2"),
    (Some("mekanism"), Some(268560), Some(187), "Mekanism", "通用机械", "tyjx mek"),
    (Some("farmers-delight"), Some(398521), Some(2820), "Farmer's Delight", "农夫乐事", "nfls"),
    (Some("appleskin"), Some(248787), Some(744), "AppleSkin", "苹果皮", "pgp 饱食度"),
    (Some("jade"), Some(324717), Some(3482), "Jade", "玉", "yu 方块信息"),
    (Some("journeymap"), Some(32274), Some(198), "JourneyMap", "旅行地图", "lxdt jm"),
    (Some("xaeros-minimap"), Some(263420), Some(1701), "Xaero's Minimap", "Xaero 的小地图", "xdt xaero小地图"),
    (Some("litematica"), Some(308892), Some(2261), "Litematica", "投影", "ty 蓝图"),
    (Some("cloth-config"), Some(348521), Some(2346), "Cloth Config API", "布料配置", "blpz 配置前置"),
    (Some("architectury-api"), Some(419699), Some(3434), "Architectury API", "Architectury API", "arch 跨加载器"),
    (Some("geckolib"), Some(388172), Some(3232), "GeckoLib", "壁虎动画库", "bhdhk gecko"),
    (Some("curios"), Some(309927), Some(2029), "Curios API", "饰品栏", "spl 饰品"),
    (Some("entityculling"), Some(448233), Some(3629), "Entity Culling", "实体渲染优化", "strryh 实体剔除"),
    (Some("spark"), Some(361579), Some(4073), "spark", "火花", "hh xnfx 性能分析器"),
    (Some("mouse-tweaks"), Some(60089), Some(1162), "Mouse Tweaks", "鼠标手势", "sbss 鼠标调整"),
    (Some("irons-spells-n-spellbooks"), Some(855414), Some(10175), "Iron's Spells 'n Spellbooks", "铁魔法", "tmf 法术书"),
    (Some("krypton"), None, Some(3399), "Krypton", "氪", "ke 网络优化"),
    (Some("ferrite-core"), Some(429235), Some(3888), "FerriteCore", "铁氧体核心", "tythx 内存优化"),
    (Some("immediatelyfast"), Some(686911), Some(7948), "ImmediatelyFast", "极速渲染", "jsrr 即刻优化"),
    (Some("modernfix"), Some(790626), Some(8714), "ModernFix", "现代化修复", "xdhxf modernfix"),
    (Some("noisium"), None, Some(12724), "Noisium", "噪声优化", "zsyh 世界生成优化"),
    (Some("c2me-fabric"), None, Some(3511), "C2ME", "区块并行优化", "qkbx c2me"),
    (Some("indium"), Some(459496), Some(3413), "Indium", "铟", "yin 钠兼容"),
    (Some("malilib"), Some(303119), Some(2298), "MaLiLib", "MaLiLib 前置库", "qzk 投影前置"),
    (Some("wthit"), Some(440979), Some(3471), "WTHIT", "高亮信息扩展", "glxx 方块信息"),
    (Some("betterf3"), Some(401648), Some(3525), "BetterF3", "更好的 F3", "ghd 调试屏幕"),
    (Some("sodium-extra"), Some(447673), Some(3701), "Sodium Extra", "钠：扩展", "nkz 钠扩展"),
    (Some("reeses-sodium-options"), Some(511319), Some(4905), "Reese's Sodium Options", "Reese 的钠视频界面", "spjm 钠界面"),
    (Some("balm"), Some(531761), Some(4485), "Balm", "Balm 前置库", "qzk balm"),
    (Some("chunky"), None, Some(6239), "Chunky", "区块预生成", "qkysc 预生成"),
    (Some("continuity"), Some(531351), Some(5074), "Continuity", "连接纹理", "ljwl 玻璃连接"),
    (Some("lambdynamiclights"), None, Some(3098), "LambDynamicLights", "动态光源", "dtgy 手持光源"),
    (Some("simple-voice-chat"), Some(416089), Some(4820), "Simple Voice Chat", "简单语音聊天", "yylt 语音"),
    (Some("distanthorizons"), Some(508933), Some(5736), "Distant Horizons", "遥远的地平线", "yydpx lod 视距"),
    (Some("xaeros-world-map"), Some(317780), Some(1702), "Xaero's World Map", "Xaero 的世界地图", "sjdt 世界地图"),
    (Some("3dskinlayers"), Some(521480), Some(4880), "3D Skin Layers", "3D 皮肤层", "3dpfc 立体皮肤"),
    (Some("entitytexturefeatures"), None, Some(6493), "Entity Texture Features", "实体纹理特性", "etf 实体贴图"),
    (Some("entity-model-features"), None, Some(9048), "Entity Model Features", "实体模型特性", "emf 实体模型"),
    (Some("waystones"), Some(245755), Some(1126), "Waystones", "传送石碑", "cssb 传送点"),
    (Some("sophisticated-backpacks"), Some(422301), Some(3452), "Sophisticated Backpacks", "精妙背包", "jmbb 背包"),
    (Some("fallingtree"), Some(349559), Some(2955), "FallingTree", "连锁砍树", "lsks 砍树"),
    (Some("zoomify"), None, Some(6506), "Zoomify", "视角缩放", "sjsf 望远镜放大"),
    (Some("sound-physics-remastered"), None, Some(5645), "Sound Physics Remastered", "真实物理声效重制", "wlsx 回声"),
    (Some("eating-animation"), None, Some(4642), "Eating Animation", "进食动画", "jsdh 吃东西"),
    (Some("not-enough-animations"), None, Some(5541), "Not Enough Animations", "更多人物动作", "gdrwdz 动作"),
    (Some("controlling"), Some(250398), Some(2059), "Controlling", "按键冲突优化", "ajct 按键搜索"),
    (Some("clumps"), Some(256717), Some(1597), "Clumps", "经验球合并", "jyqhb 经验优化"),
    (Some("carry-on"), Some(274259), Some(1323), "Carry On", "搬运", "by 搬箱子"),
    (Some("natures-compass"), Some(252848), Some(1168), "Nature's Compass", "自然罗盘", "zrlp 群系指南针"),
    (Some("explorers-compass"), Some(491794), Some(4082), "Explorer's Compass", "探险家指南针", "txjznz 结构指南针"),
    (Some("better-combat"), Some(639842), Some(7488), "Better Combat", "更好的战斗", "ghdzd 战斗动作"),
    (Some("supplementaries"), Some(412082), Some(3580), "Supplementaries", "锦致装饰", "jzzs 装饰"),
    (Some("quark"), Some(243121), Some(533), "Quark", "夸克", "kk 原版拓展"),
    (Some("biomes-o-plenty"), Some(220318), Some(50), "Biomes O' Plenty", "超多生物群系", "cdswqx bop"),
    (Some("terralith"), Some(513688), Some(6278), "Terralith", "泰拉地形", "tldx 地形生成 数据包"),
    (Some("tectonic"), Some(686836), Some(9743), "Tectonic", "板块构造地形", "bkgz 山脉地形 数据包"),
    (Some("dungeons-and-taverns"), None, Some(10437), "Dungeons and Taverns", "地牢与酒馆", "dlyjg 结构 数据包"),
    (Some("towns-and-towers"), None, Some(7265), "Towns and Towers", "城镇与高塔", "czygt 村庄 数据包"),
    (Some("incendium"), None, Some(6279), "Incendium", "炽热下界", "crxj 下界地形 数据包"),
    (Some("nullscape"), None, Some(6280), "Nullscape", "虚无末地", "xwmd 末地地形 数据包"),
    (Some("veinminer"), None, Some(12989), "VeinMiner", "连锁挖矿", "lswk 连锁挖矿 数据包"),
    (Some("complementary-reimagined"), Some(627557), Some(8566), "Complementary Shaders - Reimagined", "互补光影 · 重构", "hbgy 光影"),
    (Some("complementary-unbound"), Some(385587), Some(8566), "Complementary Shaders - Unbound", "互补光影 · 无界", "hbgy 无界光影"),
    (Some("bsl-shaders"), Some(322506), Some(4039), "BSL Shaders", "BSL 光影", "bsl 光影"),
    (Some("photon-shader"), None, Some(11938), "Photon Shaders", "光子光影", "gzgy 光影"),
    (Some("fresh-animations"), Some(453763), Some(5546), "Fresh Animations", "鲜活动画", "xhdh 实体动画 资源包"),
    (Some("bare-bones"), None, Some(4895), "Bare Bones", "极简材质", "jjcz 官方宣传片 资源包"),
    (Some("fabulously-optimized"), Some(396246), Some(5094), "Fabulously Optimized", "极致优化整合包", "jzyh fo 整合包"),
    // 已核验的热门社区整合包中英词条（用于中文搜索反查 CurseForge / Modrinth）
    (None, Some(490660), None, "DeceasedCraft - Modern Zombie Apocalypse", "亡者世界 · 现代都市僵尸启示录", "wzsj 丧尸 末日 末日启示录 僵尸启示录 deceasedcraft 整合包"),
    (None, Some(682001), None, "Cursed Walking - A Modern Zombie Apocalypse", "诅咒行者 · 现代丧尸启示录", "zzxz 丧尸 末日 启示录 zombie 整合包"),
    (None, Some(876781), None, "Better MC [FORGE] - BMC4", "更好的 MC (BMC4)", "ghdmc bmc bmc4 bettermc 整合包"),
    (None, Some(285109), None, "RLCraft", "RLCraft 真实硬核生存", "rlcraft 硬核 龙 整合包"),
];

/// 返回随程序分发的中文词典快照。
pub fn builtin_zh_mod_records() -> Vec<ZhModRecord> {
    RECORDS
        .iter()
        .map(|&(slug, cf_id, id, en, zh, aliases)| ZhModRecord {
            modrinth_slug: slug.map(str::to_owned),
            curseforge_id: cf_id,
            mcmod_id: id,
            en_name: en.into(),
            zh_name: zh.into(),
            aliases: match slug {
                Some(s) => format!("{aliases} {s}"),
                None => aliases.to_owned(),
            },
            updated_at: "2026-11-28T00:00:00Z".into(),
        })
        .collect()
}

/// 内置快照的版本化 SHA-256。序列化实际入库字段，使空 ID、字段分界、别名和时间戳均参与摘要。
pub fn builtin_zh_mod_digest() -> &'static str {
    static DIGEST: LazyLock<String> = LazyLock::new(|| snapshot_digest(&builtin_zh_mod_records()));
    &DIGEST
}

fn snapshot_digest(records: &[ZhModRecord]) -> String {
    let bytes = serde_json::to_vec(records)
        .expect("dictionary records contain only serializable strings and integers");
    format!("v2:{:x}", Sha256::digest(bytes))
}

/// 返回本次实际更新的项目数。摘要命中时无需分配快照中的字符串。
pub fn seed_builtin_zh_index(db: &AppDb) -> DmcResult<usize> {
    db.apply_builtin_zh_snapshot(builtin_zh_mod_digest(), builtin_zh_mod_records)
}

/// 联合 Modrinth slug 与 CurseForge 项目编号查词典，补全双语标题和 MC 百科链接。
pub fn enrich_hits_with_zh_index(db: &AppDb, hits: &mut [ContentSearchHit]) -> DmcResult<()> {
    let mut slugs = Vec::new();
    let mut cf_ids = Vec::new();
    for hit in hits.iter_mut() {
        if let Some(url) = &mut hit.icon_url {
            if let Some(end) = url.find(['?', '#']) {
                url.truncate(end);
            }
            // URL userinfo 规则必须包含 @，普通 CDN 路径可原地保留。
            if url.contains('@') {
                *url = redact_url_userinfo(url);
            }
        }
        if !hit.slug.is_empty() {
            slugs.push(hit.slug.as_str());
        }
        if let Some(id) = curseforge_key(hit) {
            cf_ids.push(id);
        }
    }
    if slugs.is_empty() && cf_ids.is_empty() {
        return Ok(());
    }
    let by_slug = db.lookup_zh_mods_by_slug(&slugs)?;
    let by_cf = db.lookup_zh_mods_by_curseforge_id(&cf_ids)?;
    for hit in hits {
        let cf_key = curseforge_key(hit);
        let matched = cf_key
            .and_then(|id| by_cf.get(&id))
            .or_else(|| by_slug.get(&hit.slug));
        if let Some(row) = matched {
            hit.title = format_bilingual_title(Some(&row.zh_name), &row.en_name);
            hit.mcmod_url = row.mcmod_id.map(mcmod_url);
        }
    }
    Ok(())
}

fn curseforge_key(hit: &ContentSearchHit) -> Option<i64> {
    let id = hit.curseforge_id.or_else(|| {
        (hit.source == "curseforge")
            .then(|| parse_curseforge_id(&hit.project_id))
            .flatten()
    })?;
    i64::try_from(id).ok()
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

#[cfg(test)]
#[path = "zh_index_tests.rs"]
mod tests;
