//! 界面语言（简体中文 / English）。设置里的 `language`（`""` 跟随系统 / `"zh-CN"` / `"en"`）解析成当前语言，
//! 全局保存：原生菜单、托盘、对话框、返回给界面的提示按它取文案，就地成对写 `pick("中文", "English")`（不建词典）。
//! 页面的文案在前端 common/i18n.js，语言由 boot 脚本和 state 里的 `lang` 告诉页面。
//! 日志、标识符（产品名、注册表 Run 值名、钥匙串服务名等）不翻译。

use std::sync::atomic::{AtomicBool, Ordering};

/// 设置里允许的取值：跟随系统 / 简体中文 / English
pub const SETTINGS: [&str; 3] = ["", "zh-CN", "en"];

static EN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// 给页面的代码：`zh-CN` / `en`
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en",
        }
    }
}

/// 设置值 + 系统语言 → 实际语言：跟随系统时中文系统用中文，其它语言都用英文；拿不到系统语言时用中文
pub fn resolve(setting: &str, system: Option<&str>) -> Lang {
    match setting {
        "zh-CN" => Lang::Zh,
        "en" => Lang::En,
        _ => match system {
            Some(s) if !s.to_ascii_lowercase().starts_with("zh") => Lang::En,
            _ => Lang::Zh,
        },
    }
}

/// 系统界面语言（如 `zh-Hans-CN`、`en-US`）
pub fn system_locale() -> Option<String> {
    sys_locale::get_locale()
}

/// 按设置值重新解析并保存当前语言，返回它
pub fn apply(setting: &str) -> Lang {
    let l = resolve(setting, system_locale().as_deref());
    EN.store(l == Lang::En, Ordering::Relaxed);
    l
}

pub fn current() -> Lang {
    if EN.load(Ordering::Relaxed) {
        Lang::En
    } else {
        Lang::Zh
    }
}

pub fn is_en() -> bool {
    current() == Lang::En
}

/// 按当前语言取文案
pub fn pick<'a>(zh: &'a str, en: &'a str) -> &'a str {
    if is_en() {
        en
    } else {
        zh
    }
}

/// 按当前语言取模板并填占位符：`tr("设备 {id} 已断开", "Device {id} disconnected", &[("id", &id)])`
pub fn tr(zh: &str, en: &str, args: &[(&str, &str)]) -> String {
    fill(pick(zh, en), args)
}

/// 把模板里的 `{名字}` 换成参数（没给的占位符原样保留）
pub fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in args {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_setting_and_system() {
        assert_eq!(resolve("zh-CN", Some("en-US")), Lang::Zh);
        assert_eq!(resolve("en", Some("zh-Hans-CN")), Lang::En);
        assert_eq!(resolve("", Some("zh-Hans-CN")), Lang::Zh);
        assert_eq!(resolve("", Some("zh_TW")), Lang::Zh);
        assert_eq!(resolve("", Some("en-GB")), Lang::En);
        assert_eq!(resolve("", Some("ja-JP")), Lang::En);
        assert_eq!(resolve("", None), Lang::Zh);
        assert_eq!(resolve("x", Some("fr")), Lang::En, "非法设置值按跟随系统处理");
        assert_eq!(Lang::En.code(), "en");
        assert_eq!(Lang::Zh.code(), "zh-CN");
    }

    #[test]
    fn fill_placeholders() {
        assert_eq!(fill("设备 {id}（{name}）", &[("id", "123"), ("name", "A")]), "设备 123（A）");
        assert_eq!(fill("{x} 保留", &[]), "{x} 保留");
    }
}
