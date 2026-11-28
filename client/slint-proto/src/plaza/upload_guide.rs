//! 上传整合包 (plaza title bar) and 上传新版本 (pack page). The Slint launcher has no upload form:
//! the AI assistant uploads through the launcher MCP (`modpack_upload_*` tools). The dialog
//! (`ui/upload_guide.slint`) has the player connect an AI software, then copy this request to it.

/// What the dialog uploads.
pub enum Target<'a> {
    NewPack,
    /// A new version of an existing pack.
    Version { id: &'a str, name: &'a str },
}

pub fn title(target: &Target) -> String {
    match target {
        Target::NewPack => "上传整合包".into(),
        Target::Version { name, .. } => format!("上传新版本：{name}"),
    }
}

/// The text the player sends to the AI software after it is connected.
pub fn request(target: &Target) -> String {
    let (goal, location) = match target {
        Target::NewPack => ("帮我把一个整合包上传到RDI整合广场".to_owned(), "整合包"),
        Target::Version { id, name } => (format!("帮我给RDI整合广场的整合包「{name}」上传新版本（modpack_id：{id}）"), "新版本"),
    };
    format!(
        "请用RDI启动器的工具（modpack_upload_开头）{goal}。\n\
先问我{location}在电脑上的位置（CurseForge或Modrinth导出的zip，或解压后的文件夹），\
再按工具说明一步步做：检查、分好客户端和服务端Mod、测试、上传。需要我操作时告诉我。"
    )
}

/// Master accepts uploads from players with a Microsoft account (`DEBUG || hasMsid`); dev
/// builds show the steps anyway, as Compose did.
pub fn allowed(has_msid: bool) -> bool {
    has_msid || cfg!(debug_assertions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_pack_request_asks_for_the_pack_location() {
        let text = request(&Target::NewPack);
        assert!(text.contains("上传到RDI整合广场"));
        assert!(text.contains("先问我整合包在电脑上的位置"));
        assert!(!text.contains("modpack_id"));
        assert_eq!(title(&Target::NewPack), "上传整合包");
    }

    #[test]
    fn version_request_names_the_pack_and_its_id() {
        let target = Target::Version { id: "6b066fc82181b6146857c151", name: "七七" };
        let text = request(&target);
        assert!(text.contains("整合包「七七」上传新版本（modpack_id：6b066fc82181b6146857c151）"));
        assert!(text.contains("先问我新版本在电脑上的位置"));
        assert_eq!(title(&target), "上传新版本：七七");
    }
}
