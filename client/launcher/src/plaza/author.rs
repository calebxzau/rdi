//! The pack author's tools on the pack page (Compose `ModpackInfoScreen` and
//! `ModpackUploaderManageScreen`): 修改信息, 删除整合包 and 谁能上传版本. Rules only, free of
//! Slint types; src/plaza/author_ui.rs shows them.
use super::model::Detail;
use crate::upload::draft::{CATEGORIES, MAX_CATEGORIES, icon_address, normalize_categories};
use serde::Deserialize;
use serde_json::{Value, json};

/// Compose `isAuthor`: the pack's author or davickk.
pub fn is_author(detail: &Detail, uid: &str, is_dav: bool) -> bool {
    is_dav || detail.author_id == uid
}

/// Kotlin `isAllowedModpackNameCodePoint`.
fn name_char(c: char) -> bool {
    let cp = c as u32;
    matches!(c, ' ' | '.' | '_' | '-' | '0'..='9' | 'A'..='Z' | 'a'..='z')
        || [
            (0x4E00, 0x9FFF),
            (0x3400, 0x4DBF),
            (0x20000, 0x2A6DF),
            (0x2A700, 0x2B73F),
            (0x2B740, 0x2B81F),
            (0x2B820, 0x2CEAF),
            (0xF900, 0xFAFF),
            (0x2F800, 0x2FA1F),
        ]
        .iter()
        .any(|&(start, end)| (start..=end).contains(&cp))
}

/// Kotlin `validateModpackName`, with its messages.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.starts_with(' ') || name.ends_with(' ') || !name.chars().all(name_char) {
        return Err("整合包名称只能包含字母、数字、汉字、空格或._-".into());
    }
    let len = crate::account::validate::display_length(name);
    if !(3..=32).contains(&len) {
        return Err(format!("整合包名称长度需在3~32个字符，当前为{len}（一个汉字算两个）"));
    }
    Ok(())
}

/// 修改整合包信息 (`ModpackInfoEditDraft`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InfoDraft {
    pub name: String,
    pub icon_url: String,
    pub source_url: String,
    pub info: String,
    /// `Modpack.Category` names in the order picked.
    pub categories: Vec<String>,
}

impl InfoDraft {
    /// `beginEdit`: the pack as it is.
    pub fn of(detail: &Detail) -> Self {
        Self {
            name: detail.name.clone(),
            icon_url: detail.icon.clone().unwrap_or_default(),
            source_url: detail.source_url.clone().unwrap_or_default(),
            info: detail.info.clone().unwrap_or_default(),
            categories: detail.categories.clone(),
        }
    }

    /// `ModpackCategorySelector`: a picked category is dropped; another is added while fewer than
    /// four are picked, otherwise nothing changes.
    pub fn toggle(&mut self, key: &str) {
        if let Some(index) = self.categories.iter().position(|c| c == key) {
            self.categories.remove(index);
        } else if CATEGORIES.iter().any(|(name, _)| *name == key) {
            let mut next = self.categories.clone();
            next.push(key.to_owned());
            self.categories = normalize_categories(&next);
        }
    }

    /// The checks of `saveEdit` and `OptionsDto.validate` that need no network: the name as
    /// typed, the icon address and the category count. The icon's content type is checked
    /// separately (`upload::draft::icon_is_image`).
    pub fn check(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        icon_address(&self.icon_url).map_err(|e| e.to_string())?;
        if normalize_categories(&self.categories).len() < self.categories.len() {
            return Err(format!("分类最多选择{MAX_CATEGORIES}个"));
        }
        Ok(())
    }

    /// `toOptions`: trimmed, a blank field as null. The server writes every field, so all are
    /// sent; a missing one would clear it.
    pub fn body(&self) -> Value {
        let text = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        json!({
            "name": text(&self.name),
            "iconUrl": text(&self.icon_url),
            "info": text(&self.info),
            "sourceUrl": text(&self.source_url),
            "categories": normalize_categories(&self.categories),
        })
    }
}

/// 版本上传权限: who may upload new versions besides the author.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UploaderMode {
    #[default]
    Everyone,
    AuthorOnly,
    Selected,
}

impl UploaderMode {
    pub fn index(self) -> i32 {
        match self {
            Self::Everyone => 0,
            Self::AuthorOnly => 1,
            Self::Selected => 2,
        }
    }
    pub fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::Everyone),
            1 => Some(Self::AuthorOnly),
            2 => Some(Self::Selected),
            _ => None,
        }
    }
}

/// `RAccount.Dto`; the clothes are not needed, the head is loaded by id.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Account {
    pub id: String,
    pub name: String,
}

/// `Modpack.UploaderPolicyVo`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// null: every player; empty: the author only.
    pub allow_uploader_ids: Option<Vec<String>>,
    #[serde(default)]
    pub uploaders: Vec<Account>,
}

/// `ModpackUploaderManageViewModel`'s state.
#[derive(Debug, Default)]
pub struct Uploaders {
    pub mode: UploaderMode,
    /// The 指定人 list, kept while another mode is picked.
    pub selected: Vec<String>,
    /// Names of the listed players.
    pub known: Vec<Account>,
    saved: Option<Vec<String>>,
}

impl Uploaders {
    pub fn new(policy: Policy) -> Self {
        let mode = match &policy.allow_uploader_ids {
            None => UploaderMode::Everyone,
            Some(ids) if ids.is_empty() => UploaderMode::AuthorOnly,
            Some(_) => UploaderMode::Selected,
        };
        Self {
            mode,
            selected: policy.allow_uploader_ids.clone().unwrap_or_default(),
            known: policy.uploaders,
            saved: policy.allow_uploader_ids,
        }
    }

    /// `wireValue`: what the server stores for the picked mode.
    pub fn wire(&self) -> Option<Vec<String>> {
        match self.mode {
            UploaderMode::Everyone => None,
            UploaderMode::AuthorOnly => Some(Vec::new()),
            UploaderMode::Selected => Some(self.selected.clone()),
        }
    }

    /// Something differs from what the server has.
    pub fn dirty(&self) -> bool {
        self.wire() != self.saved
    }

    /// A player found by `/uploaders/resolve` joins the list.
    pub fn add(&mut self, account: Account) -> Result<(), String> {
        if self.selected.contains(&account.id) {
            return Err("该玩家已在名单中".into());
        }
        self.selected.push(account.id.clone());
        if !self.known.iter().any(|known| known.id == account.id) {
            self.known.push(account);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str) {
        self.selected.retain(|selected| selected != id);
        self.known.retain(|known| known.id != id);
    }

    pub fn name(&self, id: &str) -> Option<&str> {
        self.known.iter().find(|known| known.id == id).map(|known| known.name.as_str())
    }

    /// `save`: the request body, or why it cannot be sent.
    pub fn body(&self) -> Result<Value, String> {
        if self.mode == UploaderMode::Selected && self.selected.is_empty() {
            return Err("请至少添加一名玩家".into());
        }
        Ok(json!({ "allowUploaderIds": self.wire() }))
    }

    /// The server took the list.
    pub fn saved(&mut self) {
        self.saved = self.wire();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail(json: Value) -> Detail {
        let mut base = json!({"name":"星门归途","authorId":"a1","modloader":"neoforge","mcVer":"V211"});
        base.as_object_mut().unwrap().extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn modpack_names_follow_kotlin() {
        assert_eq!(validate_name("星门归途"), Ok(()));
        assert_eq!(validate_name("GT New Horizons 2.7"), Ok(()));
        assert_eq!(validate_name("a_b-c.d"), Ok(()));
        let chars = "整合包名称只能包含字母、数字、汉字、空格或._-";
        assert_eq!(validate_name("").unwrap_err(), chars);
        assert_eq!(validate_name(" 星门").unwrap_err(), chars);
        assert_eq!(validate_name("星门 ").unwrap_err(), chars);
        assert_eq!(validate_name("星门!").unwrap_err(), chars);
        assert_eq!(validate_name("星门（归途）").unwrap_err(), chars);
        assert_eq!(validate_name("ab").unwrap_err(), "整合包名称长度需在3~32个字符，当前为2（一个汉字算两个）");
        assert_eq!(validate_name("星").unwrap_err(), "整合包名称长度需在3~32个字符，当前为2（一个汉字算两个）");
        assert_eq!(validate_name(&"星".repeat(17)).unwrap_err(), "整合包名称长度需在3~32个字符，当前为34（一个汉字算两个）");
        assert_eq!(validate_name(&"星".repeat(16)), Ok(()));
    }

    #[test]
    fn the_draft_starts_from_the_pack_and_sends_every_field() {
        let pack = detail(json!({"icon":"https://media.forgecdn.net/a.png","info":"简介","categories":["TECH","MEDIUM"]}));
        let mut draft = InfoDraft::of(&pack);
        assert_eq!(draft.icon_url, "https://media.forgecdn.net/a.png");
        assert_eq!(draft.source_url, "");
        assert_eq!(draft.categories, ["TECH", "MEDIUM"]);
        draft.name = " 星门归途2 ".into();
        draft.info = "  ".into();
        assert_eq!(
            draft.body(),
            json!({"name":"星门归途2","iconUrl":"https://media.forgecdn.net/a.png","info":null,"sourceUrl":null,
                "categories":["TECH","MEDIUM"]})
        );
        // The name is checked as typed, as `saveEdit` does.
        assert!(draft.check().is_err());
        draft.name = "星门归途2".into();
        assert_eq!(draft.check(), Ok(()));
        draft.icon_url = "https://example.com/a.png".into();
        assert_eq!(draft.check().unwrap_err(), "只接受整合包发布网页的图标链接");
        draft.icon_url.clear();
        assert_eq!(draft.check(), Ok(()));
    }

    #[test]
    fn categories_toggle_up_to_four() {
        let mut draft = InfoDraft::default();
        for key in ["TECH", "MAGIC", "RPG", "WAR", "OTHER", "NOPE"] {
            draft.toggle(key);
        }
        assert_eq!(draft.categories, ["TECH", "MAGIC", "RPG", "WAR"]);
        draft.toggle("MAGIC");
        draft.toggle("OTHER");
        assert_eq!(draft.categories, ["TECH", "RPG", "WAR", "OTHER"]);
        // A pack saved with too many by an older client is refused until fixed.
        draft.categories = vec!["TECH".into(), "RPG".into(), "WAR".into(), "OTHER".into(), "MAGIC".into()];
        draft.name = "星门归途".into();
        assert_eq!(draft.check().unwrap_err(), "分类最多选择4个");
    }

    #[test]
    fn only_the_author_and_davickk_manage_the_pack() {
        let pack = detail(json!({}));
        assert!(is_author(&pack, "a1", false));
        assert!(is_author(&pack, "b2", true));
        assert!(!is_author(&pack, "b2", false));
    }

    fn policy(ids: Option<&[&str]>) -> Policy {
        serde_json::from_value(json!({
            "allowUploaderIds": ids,
            "uploaders": ids.unwrap_or_default().iter().map(|id| json!({"id":id,"name":format!("玩家{id}"),"cloth":{}})).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn uploader_modes_come_from_the_stored_list() {
        assert_eq!(Uploaders::new(policy(None)).mode, UploaderMode::Everyone);
        assert_eq!(Uploaders::new(policy(Some(&[]))).mode, UploaderMode::AuthorOnly);
        let list = Uploaders::new(policy(Some(&["p1", "p2"])));
        assert_eq!(list.mode, UploaderMode::Selected);
        assert_eq!(list.name("p2"), Some("玩家p2"));
        assert!(!list.dirty());
    }

    #[test]
    fn uploader_list_changes_and_saves() {
        let mut list = Uploaders::new(policy(None));
        list.mode = UploaderMode::Selected;
        assert!(list.dirty());
        assert_eq!(list.body().unwrap_err(), "请至少添加一名玩家");
        let p1 = Account { id: "p1".into(), name: "甲".into() };
        assert_eq!(list.add(p1.clone()), Ok(()));
        assert_eq!(list.add(p1).unwrap_err(), "该玩家已在名单中");
        assert_eq!(list.body().unwrap(), json!({"allowUploaderIds":["p1"]}));
        list.saved();
        assert!(!list.dirty());
        // The list stays while another mode is picked, and comes back with 指定人.
        list.mode = UploaderMode::AuthorOnly;
        assert_eq!(list.body().unwrap(), json!({"allowUploaderIds":[]}));
        list.mode = UploaderMode::Everyone;
        assert_eq!(list.body().unwrap(), json!({"allowUploaderIds":null}));
        list.mode = UploaderMode::Selected;
        assert!(!list.dirty());
        list.remove("p1");
        assert!(list.dirty());
        assert_eq!(list.name("p1"), None);
    }
}
