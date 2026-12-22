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

/// The text the player sends to the AI software after it is connected; written in
/// English, with the agent told to answer in Mandarin.
pub fn request(target: &Target) -> String {
    let (goal, location) = match target {
        Target::NewPack => ("upload a modpack to the RDI modpack plaza (整合广场)".to_owned(), "the modpack"),
        Target::Version { id, name } => {
            (format!("upload a new version of the modpack 「{name}」 (modpack_id: {id}) on the RDI modpack plaza (整合广场)"), "the new version")
        }
    };
    format!(
        "Use the RDI launcher's tools (the ones starting with modpack_upload_) to {goal}.\n\
First ask me where {location} is on this computer (a CurseForge or Modrinth export .zip, or its unpacked folder). \
Call modpack_upload_draft_create with the path and any selected pack ID as update_modpack_id. Otherwise let the tool match the plaza by name. Tell me the target and version, ask me to choose if names are similar, and ask for an introduction, categories and an icon only for a new pack. \
Review modpack_upload_draft_analyze and loading settings before the join test. Make all changes inside this draft. Never rebuild the ZIP. Check evidence before changing sides, retest changes and obtain my approval for the form and sides before uploading. \
Tell me whenever you need me to do something.\n{}",
        crate::mcp::MANDARIN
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
        assert!(text.contains("to upload a modpack to the RDI modpack plaza"));
        assert!(text.contains("First ask me where the modpack is"));
        assert!(text.ends_with(crate::mcp::MANDARIN));
        assert!(text.contains("match the plaza by name"));
        assert_eq!(title(&Target::NewPack), "上传整合包");
    }

    #[test]
    fn version_request_names_the_pack_and_its_id() {
        let target = Target::Version { id: "6b066fc82181b6146857c151", name: "七七" };
        let text = request(&target);
        assert!(text.contains("a new version of the modpack 「七七」 (modpack_id: 6b066fc82181b6146857c151)"));
        assert!(text.contains("First ask me where the new version is"));
        assert!(text.ends_with(crate::mcp::MANDARIN));
        assert_eq!(title(&target), "上传新版本：七七");
    }
}
