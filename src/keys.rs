use std::collections::{HashMap, HashSet};

pub const DEEPL_KEY: &str = "deepl-key";
pub const OPENAI_KEY: &str = "openai-key";
pub const SILICONFLOW_KEY: &str = "siliconflow-key";
pub const ZHIPU_KEY: &str = "zhipu-key";
pub const BAIDU_APPID: &str = "baidu-appid";
pub const BAIDU_KEY: &str = "baidu-key";
pub const TENCENT_SECRET_ID: &str = "tencent-secretid";
pub const TENCENT_SECRET_KEY: &str = "tencent-secretkey";
pub const YOUDAO_APP_KEY: &str = "youdao-appkey";
pub const YOUDAO_SECRET: &str = "youdao-secret";
pub const YOUDAO_WEB_KEY: &str = "youdao-web-translation";
pub const YOUDAO_WEB_DICT_KEY: &str = "youdao-web-dictionary";
pub const AZURE_KEY: &str = "azure-key";
pub const AZURE_REGION: &str = "azure-region";
pub const VOLCENGINE_ACCESS_KEY: &str = "volcengine-access-key";
pub const VOLCENGINE_SECRET_KEY: &str = "volcengine-secret-key";

fn all_names(services: &crate::config::ServiceSettings) -> impl Iterator<Item = String> + '_ {
    [
        DEEPL_KEY,
        OPENAI_KEY,
        SILICONFLOW_KEY,
        ZHIPU_KEY,
        BAIDU_APPID,
        BAIDU_KEY,
        TENCENT_SECRET_ID,
        TENCENT_SECRET_KEY,
        YOUDAO_APP_KEY,
        YOUDAO_SECRET,
        YOUDAO_WEB_KEY,
        YOUDAO_WEB_DICT_KEY,
        AZURE_KEY,
        AZURE_REGION,
        VOLCENGINE_ACCESS_KEY,
        VOLCENGINE_SECRET_KEY,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(
        services
            .custom
            .iter()
            .map(|s| crate::translate::Service::Custom(s.id).name()),
    )
}

fn entry(name: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("glosyn", name).map_err(|e| format!("凭据库不可用: {e}"))
}

fn read(name: &str) -> Result<Option<String>, String> {
    match entry(name)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(format!("读取凭据失败: {err}")),
    }
}

fn set(name: &str, value: &str) -> Result<(), String> {
    let e = entry(name)?;
    if value.is_empty() {
        match e.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!("删除凭据失败: {err}")),
        }
    } else {
        e.set_password(value)
            .map_err(|err| format!("保存凭据失败: {err}"))
    }
}

/// A failed settings save must not leave an existing service pointing at a replaced or deleted key.
pub fn save_with_edits(
    edits: &HashMap<String, String>,
    cleared: &HashSet<String>,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut changes: HashMap<&str, &str> = cleared.iter().map(|name| (name.as_str(), "")).collect();
    changes.extend(
        edits
            .iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(k, v)| (k.as_str(), v.trim())),
    );
    let mut previous = Vec::new();
    let result = (|| {
        for (name, value) in changes {
            let old = read(name)?.unwrap_or_default();
            if old != value {
                set(name, value)?;
                previous.push((name, old));
            }
        }
        persist()
    })();
    if let Err(mut error) = result {
        for (name, old) in previous.into_iter().rev() {
            if let Err(err) = set(name, &old) {
                error.push_str(&format!("；还原凭据失败：{err}"));
            }
        }
        return Err(error);
    }
    Ok(())
}

#[derive(Clone, Default)]
pub struct Credentials {
    values: HashMap<String, String>,
}

impl Credentials {
    pub fn load(services: &crate::config::ServiceSettings) -> Self {
        let mut values = HashMap::new();
        for name in all_names(services) {
            if let Ok(Some(value)) = read(&name) {
                values.insert(name, value);
            }
        }
        Self { values }
    }

    pub fn configured(&self) -> HashSet<String> {
        self.values.keys().cloned().collect()
    }

    pub fn with_edits(&self, edits: &HashMap<String, String>, cleared: &HashSet<String>) -> Self {
        let mut next = self.clone();
        for name in cleared {
            next.values.remove(name);
        }
        for (name, value) in edits {
            if !value.trim().is_empty() {
                next.values.insert(name.clone(), value.trim().to_owned());
            }
        }
        next
    }

    pub fn get(&self, name: &str) -> String {
        self.values.get(name).cloned().unwrap_or_default()
    }

    pub fn require(&self, names: &[&str]) -> Result<(), crate::translate::TranslateError> {
        if names.iter().any(|n| self.get(n).trim().is_empty()) {
            return Err(crate::translate::TranslateError::NotConfigured);
        }
        Ok(())
    }
}
