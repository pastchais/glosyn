use crate::config::{AppSceneRule, ReplacementPolicy};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppScene {
    pub app_name: String,
    pub label: String,
    pub llm_profile: Option<String>,
    pub target_language: Option<String>,
    pub strip_code_comments: Option<bool>,
    pub flatten_newlines: Option<bool>,
    pub replacement_policy: ReplacementPolicy,
    pub is_custom: bool,
}

pub(crate) fn for_window(window: isize, settings: &crate::config::Settings) -> Option<AppScene> {
    if !settings.app_scene_presets || window == 0 {
        return None;
    }
    let executable = crate::platform::process_executable_name(window)?;
    let title = crate::platform::window_title(window);
    detect_scene(&executable, title.as_deref(), &settings.app_scene_rules)
}

pub fn detect_scene(
    exe_name: &str,
    window_title: Option<&str>,
    custom_rules: &[AppSceneRule],
) -> Option<AppScene> {
    let name = exe_name
        .rsplit(['\\', '/'])
        .next()?
        .trim()
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    if let Some(rule) = custom_rules
        .iter()
        .find(|rule| rule.enabled && crate::trigger::is_app_excluded(&name, &rule.app_pattern))
    {
        return Some(AppScene {
            app_name: name,
            label: rule.label.clone(),
            llm_profile: (!rule.llm_profile.is_empty()).then(|| rule.llm_profile.clone()),
            target_language: (!rule.target_language.is_empty())
                .then(|| rule.target_language.clone()),
            strip_code_comments: rule.strip_code_comments,
            flatten_newlines: rule.flatten_newlines,
            replacement_policy: rule.replacement_policy,
            is_custom: true,
        });
    }

    if matches!(
        name.as_str(),
        "msedge.exe" | "chrome.exe" | "firefox.exe" | "brave.exe" | "vivaldi.exe" | "arc.exe"
    ) && window_title.is_some_and(|title| title.to_ascii_lowercase().contains(".pdf"))
    {
        return Some(AppScene {
            app_name: name,
            label: "阅读 (PDF)".into(),
            llm_profile: Some("academic".into()),
            target_language: None,
            strip_code_comments: None,
            flatten_newlines: Some(true),
            replacement_policy: ReplacementPolicy::Auto,
            is_custom: false,
        });
    }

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
        ("开发", "technical", Some(true), Some(false))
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
        ("阅读", "academic", Some(false), Some(true))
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
        ("沟通", "natural", Some(false), Some(false))
    } else {
        return None;
    };
    Some(AppScene {
        app_name: name,
        label: label.into(),
        llm_profile: Some(llm_profile.into()),
        target_language: None,
        strip_code_comments,
        flatten_newlines,
        replacement_policy: ReplacementPolicy::Auto,
        is_custom: false,
    })
}

#[cfg(test)]
pub fn detect_for_executable(exe_name: &str) -> Option<AppScene> {
    detect_scene(exe_name, None, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_app_names_case_insensitively_and_from_paths() {
        let scene = detect_for_executable(r"C:\Program Files\Microsoft VS Code\Code.exe").unwrap();
        assert_eq!(scene.app_name, "code.exe");
        assert_eq!(scene.label, "开发");
        assert_eq!(scene.llm_profile.as_deref(), Some("technical"));
        assert_eq!(scene.strip_code_comments, Some(true));
        assert_eq!(scene.flatten_newlines, Some(false));
        assert_eq!(detect_for_executable("SLACK.EXE").unwrap().label, "沟通");
        assert_eq!(
            detect_for_executable("SumatraPDF.exe")
                .unwrap()
                .llm_profile
                .as_deref(),
            Some("academic")
        );
    }

    #[test]
    fn browser_pdf_titles_select_the_reading_scene() {
        let scene = detect_scene("chrome.exe", Some("paper.PDF — Google Chrome"), &[]).unwrap();
        assert_eq!(scene.label, "阅读 (PDF)");
        assert_eq!(scene.llm_profile.as_deref(), Some("academic"));
        assert_eq!(scene.flatten_newlines, Some(true));
        assert!(detect_scene("chrome.exe", Some("Google Chrome"), &[]).is_none());
    }

    #[test]
    fn custom_rules_override_builtins_and_support_executable_lists() {
        let rule = AppSceneRule {
            app_pattern: "code; slack.exe，notes".into(),
            label: "自定义".into(),
            target_language: "zh".into(),
            replacement_policy: ReplacementPolicy::CopyOnly,
            ..Default::default()
        };
        let scene = detect_scene("Code.exe", None, &[rule]).unwrap();
        assert_eq!(scene.label, "自定义");
        assert_eq!(scene.target_language.as_deref(), Some("zh"));
        assert_eq!(scene.replacement_policy, ReplacementPolicy::CopyOnly);
        assert!(scene.is_custom);
    }

    #[test]
    fn unknown_executables_return_none() {
        assert!(detect_for_executable("unknown.exe").is_none());
        assert!(detect_for_executable("C:\\Other\\app.bin").is_none());
    }
}
