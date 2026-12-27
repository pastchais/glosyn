use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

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

#[cfg(not(test))]
fn entry(name: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("glosyn", name).map_err(|e| format!("凭据库不可用: {e}"))
}

#[cfg(not(test))]
fn read(name: &str) -> Result<Option<String>, String> {
    match entry(name)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(format!("读取凭据失败: {err}")),
    }
}

#[cfg(not(test))]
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

#[cfg(test)]
thread_local! {
    static TEST_KEYS: std::cell::RefCell<HashMap<String, String>> = std::cell::RefCell::default();
    static FAIL_NEXT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn read(name: &str) -> Result<Option<String>, String> {
    if FAIL_NEXT_READ.replace(false) {
        return Err("凭据服务暂不可用".into());
    }
    Ok(TEST_KEYS.with_borrow(|keys| keys.get(name).cloned()))
}

#[cfg(test)]
fn set(name: &str, value: &str) -> Result<(), String> {
    TEST_KEYS.with_borrow_mut(|keys| {
        if value.is_empty() {
            keys.remove(name);
        } else {
            keys.insert(name.to_owned(), value.to_owned());
        }
    });
    Ok(())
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
    values: Arc<HashMap<String, OnceLock<Option<String>>>>,
}

impl Credentials {
    pub fn load(services: &crate::config::ServiceSettings) -> Self {
        let values = all_names(services)
            .map(|name| (name, OnceLock::new()))
            .collect();
        Self {
            values: Arc::new(values),
        }
    }

    fn value(&self, name: &str) -> Option<&str> {
        let slot = self.values.get(name)?;
        if slot.get().is_none() {
            match read(name) {
                Ok(value) => {
                    slot.get_or_init(|| value);
                }
                Err(error) => {
                    crate::diagnostics::warn(
                        crate::diagnostics::Category::System,
                        "credential_read_failed",
                        serde_json::json!({"reason": error}),
                    );
                }
            }
        }
        slot.get()?.as_deref()
    }

    pub fn configured(&self) -> HashSet<String> {
        self.values
            .keys()
            .filter(|name| self.value(name).is_some())
            .cloned()
            .collect()
    }

    pub fn with_edits(&self, edits: &HashMap<String, String>, cleared: &HashSet<String>) -> Self {
        let mut next = self.clone();
        let values = Arc::make_mut(&mut next.values);
        for name in cleared {
            values.remove(name);
        }
        for (name, value) in edits {
            if !value.trim().is_empty() {
                values.insert(name.clone(), OnceLock::from(Some(value.trim().to_owned())));
            }
        }
        next
    }

    pub fn get(&self, name: &str) -> String {
        self.value(name).unwrap_or_default().to_owned()
    }

    pub fn require(&self, names: &[&str]) -> Result<(), crate::translate::TranslateError> {
        if names
            .iter()
            .any(|name| self.value(name).is_none_or(|value| value.trim().is_empty()))
        {
            return Err(crate::translate::TranslateError::NotConfigured);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_retry_transient_errors_but_cache_confirmed_absence() {
        set(DEEPL_KEY, "available").unwrap();
        let credentials = Credentials::load(&Default::default());
        let copy = credentials.clone();
        FAIL_NEXT_READ.set(true);
        assert!(credentials.require(&[DEEPL_KEY]).is_err());
        assert_eq!(copy.get(DEEPL_KEY), "available");
        assert_eq!(credentials.get(OPENAI_KEY), "");
        set(OPENAI_KEY, "later").unwrap();
        assert_eq!(copy.get(OPENAI_KEY), "");
    }

    #[test]
    fn credentials_preserve_unread_keys_and_roll_back_failed_settings_saves() {
        let services = crate::config::ServiceSettings::default();
        set(DEEPL_KEY, "original").unwrap();
        let credentials = Credentials::load(&services);
        let edits = HashMap::from([(OPENAI_KEY.to_owned(), "new".to_owned())]);
        let cleared = HashSet::from([DEEPL_KEY.to_owned()]);
        assert!(save_with_edits(&edits, &cleared, || Err("写入失败".to_owned())).is_err());
        assert_eq!(
            credentials.configured(),
            HashSet::from([DEEPL_KEY.to_owned()])
        );
        assert_eq!(credentials.get(DEEPL_KEY), "original");
        save_with_edits(&edits, &cleared, || Ok(())).unwrap();
        let after = Credentials::load(&services);
        assert_eq!(after.configured(), HashSet::from([OPENAI_KEY.to_owned()]));
        assert_eq!(after.get(OPENAI_KEY), "new");
        assert_eq!(credentials.get(DEEPL_KEY), "original");
        set(OPENAI_KEY, "").unwrap();
    }

    #[test]
    fn credentials_are_lazy_shared_and_isolated_from_draft_edits() {
        let mut services = crate::config::ServiceSettings::default();
        let custom = services.add_custom().name();
        let credentials = Credentials::load(&services);
        let copy = credentials.clone();
        assert!(Arc::ptr_eq(&credentials.values, &copy.values));
        assert!(credentials.values.values().all(|slot| slot.get().is_none()));
        assert!(credentials.require(&[]).is_ok());
        for (name, slot) in credentials.values.iter() {
            slot.set((name == &custom).then(|| "previous".to_owned()))
                .unwrap();
        }
        let draft = copy.with_edits(
            &HashMap::from([(DEEPL_KEY.to_owned(), " changed ".to_owned())]),
            &HashSet::from([custom.clone()]),
        );
        assert_eq!(credentials.configured(), HashSet::from([custom.clone()]));
        assert_eq!(credentials.get(&custom), "previous");
        assert_eq!(draft.configured(), HashSet::from([DEEPL_KEY.to_owned()]));
        assert_eq!(draft.get(DEEPL_KEY), "changed");
        assert!(draft.require(&[&custom]).is_err());
    }
}
