use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

/// `Modpack.MAX_CATEGORY_COUNT`.
pub const MAX_CATEGORIES: usize = 4;

/// `Modpack.Category`: the enum names the server takes, with the Chinese label (its Nerd Font
/// glyph left out).
pub const CATEGORIES: &[(&str, &str)] = &[
    ("LARGE", "大型"),
    ("MEDIUM", "中型"),
    ("SMALL", "小型"),
    ("MAGIC", "魔法"),
    ("HARDCORE", "硬核"),
    ("SKYBLOCK", "空岛"),
    ("VANILLA", "纯净"),
    ("TECH", "科技"),
    ("STORY", "剧情"),
    ("ADVENTURE", "探险"),
    ("CASUAL", "休闲"),
    ("MANAGE", "经营"),
    ("APOCALYPSE", "末日"),
    ("WAR", "战争"),
    ("HEAVY_MOD", "魔改"),
    ("RPG", "RPG"),
    ("COMBAT", "战斗"),
    ("LIGHT_MOD", "轻量"),
    ("OPTIMIZE", "优化"),
    ("OTHER", "其他"),
];

/// `MODPACK_ICON_ALLOWED_DOMAINS`.
pub const ICON_DOMAINS: &[&str] = &[
    "forgecdn.net",
    "curseforge.com",
    "modrinth.com",
    "xyeidc.com",
    "bbsmc.net",
    "mcmod.cn",
    "candycake.cloud",
    "hdslb.com",
    "bilibili.com",
];

/// Omitted fields keep their current values. Empty URLs clear an existing link.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackInfo {
    pub name: Option<String>,
    pub summary: Option<String>,
    pub icon_url: Option<String>,
    pub source_url: Option<String>,
    pub categories: Option<Vec<String>>,
}

impl PackInfo {
    pub fn check(&self) -> Result<()> {
        ensure!(self != &Self::default(), "没有修改整合包信息");
        if let Some(name) = &self.name {
            ensure!(!name.trim().is_empty(), "包名不能为空");
        }
        if let Some(categories) = &self.categories {
            ensure!(
                categories.len() <= MAX_CATEGORIES,
                "分类最多选择{MAX_CATEGORIES}个"
            );
            for (i, c) in categories.iter().enumerate() {
                ensure!(
                    CATEGORIES.iter().any(|(name, _)| name == c) && !categories[..i].contains(c),
                    "无效或重复的分类{c}"
                );
            }
        }
        Ok(())
    }
}
