#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct AppScene {
    pub app_name: String,
    pub label: &'static str,
    pub llm_profile: &'static str,
    pub strip_code_comments: bool,
    pub flatten_newlines: bool,
}

#[allow(dead_code)]
pub fn detect_for_executable(exe_name: &str) -> Option<AppScene> {
    let name = exe_name
        .rsplit(['\\', '/'])
        .next()?
        .trim()
        .to_ascii_lowercase();
    let (label, llm_profile, strip_code_comments, flatten_newlines) = if matches!(
        name.as_str(),
        "code.exe"
            | "cursor.exe"
            | "windsurf.exe"
            | "idea64.exe"
            | "clion64.exe"
            | "pycharm64.exe"
            | "rustrover64.exe"
            | "goland64.exe"
            | "webstorm64.exe"
            | "devenv.exe"
            | "windowsterminal.exe"
            | "wt.exe"
            | "alacritty.exe"
            | "wezterm-gui.exe"
            | "zed.exe"
    ) {
        ("开发", "technical", true, false)
    } else if matches!(
        name.as_str(),
        "acrobat.exe"
            | "acrord32.exe"
            | "sumatrapdf.exe"
            | "zotero.exe"
            | "foxitpdfreader.exe"
            | "foxitreader.exe"
            | "cajviewer.exe"
            | "koodo-reader.exe"
    ) {
        ("阅读", "academic", false, true)
    } else if matches!(
        name.as_str(),
        "wechat.exe"
            | "weixin.exe"
            | "feishu.exe"
            | "lark.exe"
            | "slack.exe"
            | "discord.exe"
            | "telegram.exe"
            | "qq.exe"
            | "dingtalk.exe"
            | "teams.exe"
            | "ms-teams.exe"
    ) {
        ("沟通", "natural", false, false)
    } else {
        return None;
    };
    Some(AppScene {
        app_name: name,
        label,
        llm_profile,
        strip_code_comments,
        flatten_newlines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_app_names_case_insensitively_and_from_paths() {
        let scene = detect_for_executable(r"C:\Program Files\Microsoft VS Code\Code.exe").unwrap();
        assert_eq!(scene.app_name, "code.exe");
        assert_eq!(scene.label, "开发");
        assert_eq!(scene.llm_profile, "technical");
        assert!(scene.strip_code_comments);
        assert!(!scene.flatten_newlines);
        assert_eq!(detect_for_executable("SLACK.EXE").unwrap().label, "沟通");
        assert_eq!(
            detect_for_executable("SumatraPDF.exe").unwrap().llm_profile,
            "academic"
        );
    }

    #[test]
    fn unknown_executables_return_none() {
        assert!(detect_for_executable("unknown.exe").is_none());
        assert!(detect_for_executable("C:\\Other\\app.bin").is_none());
    }
}
