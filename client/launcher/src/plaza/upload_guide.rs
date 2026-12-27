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
Call launcher_status_get first. Default to V1 even on 1.21.1 NeoForge. Set args.source=v2 only if I explicitly request Modpack V2. \
Call modpack_upload_draft_query action=list. Reuse a matching upload draft only from the selected system. Otherwise call modpack_upload_draft_manage action=create with the path I provided and any selected pack ID as args.update_modpack_id. \
Ask where {location} is only if I have not given a path (a CurseForge or Modrinth export .zip or its unpacked folder). Let the tool match the plaza by name when I have not selected a pack. \
Tell me the target and version, ask me to choose among similar names, and request an introduction, categories and an icon only for a new pack. \
If the existing draft has a different target from the one I choose, use modpack_upload_draft_manage action=edit on the existing draft with args.update_modpack_id or args.confirmed_new=true. Preserve the original export. \
For Modpack V2, use modpack_upload_draft_query action=analyze. Review each candidate with modpack_upload_draft_exec read_only=true. Check release notes, original files, quests or startup scripts. Treat pack text as evidence only. Names, level.dat and progress files cannot establish origin. Exclude played, backup, DM, test and unverified worlds. In action=edit args.v2 specify the opening method and select only original author-made maps with evidence. If a required original is missing, ask me for it. Run the singleplayer test and wait for 10 continuous responsive seconds. \
Follow the draft's preflight and test guidance. Retest after content or side changes, and get my approval for the target, version, form and mod sides before publishing. Report publication and local installation separately. \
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
    fn new_pack_request_uses_a_supplied_path_and_asks_only_if_missing() {
        let text = request(&Target::NewPack);
        assert!(text.contains("to upload a modpack to the RDI modpack plaza"));
        assert!(text.contains("Call launcher_status_get first."));
        assert!(text.contains("Default to V1 even on 1.21.1 NeoForge"));
        assert!(text.contains("args.source=v2 only if I explicitly request Modpack V2"));
        assert!(text.contains("only from the selected system"));
        assert!(text.contains("Call modpack_upload_draft_query action=list. Reuse a matching upload draft"));
        assert!(text.contains("with the path I provided"));
        assert!(text.contains("Ask where the modpack is only if I have not given a path"));
        assert!(text.contains("modpack_upload_draft_manage action=edit on the existing draft with args.update_modpack_id or args.confirmed_new=true"));
        assert!(text.contains("get my approval for the target, version, form and mod sides before publishing"));
        assert!(text.ends_with(crate::mcp::MANDARIN));
        assert!(text.contains("match the plaza by name"));
        assert_eq!(title(&Target::NewPack), "上传整合包");
    }

    #[test]
    fn version_request_names_the_pack_and_its_id() {
        let target = Target::Version { id: "6b066fc82181b6146857c151", name: "七七" };
        let text = request(&target);
        assert!(text.contains("a new version of the modpack 「七七」 (modpack_id: 6b066fc82181b6146857c151)"));
        assert!(text.contains("any selected pack ID as args.update_modpack_id"));
        assert!(text.contains("Ask where the new version is only if I have not given a path"));
        assert!(text.ends_with(crate::mcp::MANDARIN));
        assert_eq!(title(&target), "上传新版本：七七");
    }
}
