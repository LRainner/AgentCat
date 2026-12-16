//! Backend message localization.
//!
//! Every user-facing string the Rust side produces (status summaries and command
//! errors alike) is looked up through this module instead of being hard-coded in
//! one language. The key is the English sentence with `{name}` placeholders, so
//! a missing table entry still renders something readable in English rather than
//! an opaque identifier.
//!
//! The renderer decides the language (it already resolves `system` through
//! `navigator.language`) and pushes the result with the `set_ui_language`
//! command, so the backend never has to guess the platform locale.

use std::sync::atomic::{AtomicU8, Ordering};

/// Shorthand for [`t`]/[`tr`] that keeps call sites short:
///
/// ```ignore
/// return Err(tr!("The pet window does not exist"));
/// return Err(tr!("Failed to read {path}: {error}", path = path.display(), error = error));
/// ```
#[macro_export]
macro_rules! tr {
    ($key:literal) => {
        $crate::i18n::t($key).to_string()
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {{
        $crate::i18n::tr(
            $key,
            &[$( (stringify!($name), ($value).to_string()) ),+],
        )
    }};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Cn,
}

const EN: u8 = 0;
const CN: u8 = 1;

static ACTIVE_LANGUAGE: AtomicU8 = AtomicU8::new(EN);

pub fn parse(value: &str) -> Lang {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.starts_with("cn") || normalized.starts_with("zh") || normalized == "chinese" {
        Lang::Cn
    } else {
        Lang::En
    }
}

pub fn set_language(lang: Lang) {
    let encoded = match lang {
        Lang::En => EN,
        Lang::Cn => CN,
    };
    ACTIVE_LANGUAGE.store(encoded, Ordering::Relaxed);
}

pub fn language() -> Lang {
    if ACTIVE_LANGUAGE.load(Ordering::Relaxed) == CN {
        Lang::Cn
    } else {
        Lang::En
    }
}

struct Entry {
    key: &'static str,
    cn: &'static str,
}

/// English is the key itself, so only translations are listed here.
const ENTRIES: &[Entry] = &[
    Entry { key: "Unable to determine the user home directory", cn: "无法确定用户主目录" },
    Entry { key: "Unable to determine the Agent Cat executable: {error}", cn: "无法确定 Agent Cat 可执行文件：{error}" },
    Entry { key: "Unable to determine the Claude Code config directory", cn: "无法确定 Claude Code 配置目录" },
    Entry { key: "Unable to run {program}: {error}", cn: "无法运行 {program}：{error}" },
    Entry { key: "Unable to start the hook test: {error}", cn: "无法启动 Hook 测试：{error}" },
    Entry { key: "Unable to write the hook test input", cn: "无法写入 Hook 测试输入" },
    Entry { key: "Unable to open the folder in the file manager: {error}", cn: "无法在文件管理器中打开：{error}" },
    Entry { key: "Unable to open the folder in Finder: {error}", cn: "无法在 Finder 中打开：{error}" },
    Entry { key: "Unable to open File Explorer (ShellExecuteW error {status})", cn: "无法在文件资源管理器中打开（ShellExecuteW 错误码 {status}）" },

    Entry { key: "Failed to read {path}: {error}", cn: "读取 {path} 失败：{error}" },
    Entry { key: "Failed to parse {path}: {error}", cn: "解析 {path} 失败：{error}" },
    Entry { key: "Failed to create {path}: {error}", cn: "创建 {path} 失败：{error}" },
    Entry { key: "Failed to write {path}: {error}", cn: "写入 {path} 失败：{error}" },
    Entry { key: "Failed to sync {path}: {error}", cn: "同步 {path} 失败：{error}" },
    Entry { key: "Failed to replace {path}: {error}", cn: "替换 {path} 失败：{error}" },
    Entry { key: "Failed to bind {path}: {error}", cn: "绑定 {path} 失败：{error}" },
    Entry { key: "Failed to read permissions of {path}: {error}", cn: "读取 {path} 权限失败：{error}" },
    Entry { key: "Failed to set permissions on {path}: {error}", cn: "设置 {path} 权限失败：{error}" },

    Entry { key: "Unsupported agent: {agent}", cn: "不支持的 Agent：{agent}" },
    Entry { key: "Unsupported config version {version}", cn: "不支持配置版本 {version}" },
    Entry { key: "Unsupported test event", cn: "不支持的测试事件" },
    Entry { key: "The target path has no parent directory", cn: "目标路径没有父目录" },

    Entry { key: "Agent Cat hooks for {agent} are installed", cn: "{agent} 的 Agent Cat Hook 已安装" },
    Entry { key: "Agent Cat hooks for {agent} are not installed yet", cn: "尚未安装 {agent} 的 Agent Cat Hook" },
    Entry { key: "Claude Code has disabled all hooks globally", cn: "Claude Code 已全局禁用所有 Hooks" },
    Entry { key: "{installed}/{expected} events installed, repair required", cn: "已安装 {installed}/{expected} 个事件，需要修复" },
    Entry { key: "{path} must be a JSON object at the top level; the original file was left untouched", cn: "{path} 顶层必须是 JSON 对象；未覆盖原文件" },
    Entry { key: "The hooks field in {path} must be an object; the original file was left untouched", cn: "{path} 的 hooks 字段必须是对象；未覆盖原文件" },
    Entry { key: "hooks.{event} must be an array; the original file was left untouched", cn: "hooks.{event} 必须是数组；未覆盖原文件" },
    Entry { key: "{path} could not be parsed: {error}. Agent Cat will not overwrite it, to protect existing hooks.", cn: "{path} 无法解析：{error}。为保护现有 Hook，Agent Cat 不会覆盖它。" },

    Entry { key: "The hook status receiver is not running; restart Agent Cat", cn: "Hook 状态接收器未运行，请重启 Agent Cat" },
    Entry { key: "The hook test completion event never reached Agent Cat; try restarting the app", cn: "Hook 测试结束事件未到达 Agent Cat，请尝试重启应用" },
    Entry { key: "Failed to write the hook test: {error}", cn: "写入 Hook 测试失败：{error}" },
    Entry { key: "Failed while waiting for the hook test: {error}", cn: "等待 Hook 测试失败：{error}" },
    Entry { key: "The hook test process exited abnormally", cn: "Hook 测试进程异常退出" },
    Entry { key: "Agent Cat live status test", cn: "Agent Cat 实时状态测试" },
    Entry { key: "Agent Cat connection test", cn: "Agent Cat 连接测试" },
    Entry { key: "Failed to start the hook service: {error}", cn: "启动 Hook 服务失败：{error}" },

    Entry { key: "Failed to inspect the existing socket: {error}", cn: "检查旧 socket 失败：{error}" },
    Entry { key: "{path} already exists and is not a Unix socket", cn: "{path} 已存在且不是 Unix socket" },
    Entry { key: "Failed to remove the old socket: {error}", cn: "清理旧 socket 失败：{error}" },
    Entry { key: "Failed to read the hook endpoint {path}: {error}", cn: "读取 Hook 端点 {path} 失败：{error}" },
    Entry { key: "The hook endpoint {path} is invalid", cn: "Hook 端点 {path} 无效" },
    Entry { key: "Failed to remove the old hook endpoint: {error}", cn: "清理旧 Hook 端点失败：{error}" },
    Entry { key: "Failed to bind the local hook port: {error}", cn: "绑定本地 Hook 端口失败：{error}" },
    Entry { key: "Failed to read the local hook port: {error}", cn: "读取本地 Hook 端口失败：{error}" },
    Entry { key: "Failed to start the Agent transcript observer: {error}", cn: "启动 Agent transcript 观察器失败：{error}" },

    Entry { key: "Show Pet", cn: "显示宠物" },
    Entry { key: "Settings…", cn: "设置…" },
    Entry { key: "Always on top", cn: "始终置顶" },
    Entry { key: "Mouse passthrough", cn: "鼠标穿透" },
    Entry { key: "Lock position", cn: "锁定位置" },
    Entry { key: "Launch at login", cn: "登录时启动" },
    Entry { key: "Quit Agent Cat", cn: "退出 Agent Cat" },
    Entry { key: "Failed to load the menu bar icon: {error}", cn: "加载菜单栏图标失败：{error}" },
    Entry { key: "Failed to start the fullscreen observer thread: {error}", cn: "启动全屏监听线程失败：{error}" },
    Entry { key: "Failed to start the fullscreen event thread: {error}", cn: "启动全屏事件线程失败：{error}" },
    Entry { key: "The fullscreen observer is already running", cn: "全屏观察器已经启动" },
    Entry { key: "The pet window handle is unavailable", cn: "宠物窗口句柄不可用" },

    Entry { key: "A window drag is already in progress", cn: "已有窗口拖动正在进行" },
    Entry { key: "Window drag state is unavailable", cn: "窗口拖动状态不可用" },

    Entry { key: "The pet window does not exist", cn: "宠物窗口不存在" },
    Entry { key: "The status window does not exist", cn: "状态窗口不存在" },
    Entry { key: "No display was found", cn: "找不到显示器" },
    Entry { key: "Unknown menu setting", cn: "未知菜单设置" },
    Entry { key: "Menu state is not available", cn: "菜单状态不存在" },
    Entry { key: "Unknown window", cn: "未知窗口" },
    Entry { key: "Only PNG or WebP spritesheets can be read", cn: "只允许读取 PNG 或 WebP spritesheet" },
    Entry { key: "The spritesheet is missing or larger than 24 MiB", cn: "spritesheet 不存在或超过 24 MiB" },
    Entry { key: "version must be 1, 2, or 3", cn: "version 必须是 1、2 或 3" },
    Entry { key: "Failed to decode {path}: {error}", cn: "解码 {path} 失败：{error}" },
    Entry { key: "The spritesheet size does not match its version", cn: "spritesheet 尺寸与版本不一致" },

    Entry { key: "Failed to read the manifest: {error}", cn: "读取 manifest 失败：{error}" },
    Entry { key: "pet.json exceeds 256 KiB", cn: "pet.json 超过 256 KiB" },
    Entry { key: "Invalid pet.json: {error}", cn: "pet.json 无效：{error}" },
    Entry { key: "The pet id or displayName is too long", cn: "id 或 displayName 过长" },
    Entry { key: "description or spritesheetPath is too long", cn: "description 或 spritesheetPath 过长" },
    Entry { key: "Unsupported spriteVersionNumber={version}", cn: "不支持 spriteVersionNumber={version}" },
    Entry { key: "pet.json has no parent directory", cn: "pet.json 没有父目录" },
    Entry { key: "spritesheetPath must be a relative path inside the pet directory", cn: "spritesheetPath 必须是宠物目录内的相对路径" },
    Entry { key: "spritesheet must be a PNG or WebP file", cn: "spritesheet 只支持 PNG 或 WebP" },
    Entry { key: "Failed to open the spritesheet: {error}", cn: "打开 spritesheet 失败：{error}" },
    Entry { key: "Failed to read the spritesheet size: {error}", cn: "读取 spritesheet 尺寸失败：{error}" },
    Entry { key: "The spritesheet is {width}×{height}; version {version} must be 1536×{expected}", cn: "spritesheet 为 {width}×{height}，{version} 版应为 1536×{expected}" },
    Entry { key: "The pet directory has no usable name", cn: "宠物目录没有可用名称" },

    Entry { key: "Built-in pet scanning found no spritesheets under {path}", cn: "在 {path} 下没有找到内置宠物精灵图" },

    Entry { key: "Failed to read metadata for {path}: {error}", cn: "读取 {path} 元数据失败：{error}" },
    Entry { key: "Failed to open {path}: {error}", cn: "打开 {path} 失败：{error}" },
    Entry { key: "Failed to read the built-in spritesheet: {error}", cn: "读取内置 spritesheet 失败：{error}" },
    Entry { key: "The built-in spritesheet is {width}×{height}; the expected sizes are 1536×1872, 1536×2288, or 1536×3536", cn: "内置 spritesheet 为 {width}×{height}，应为 1536×1872、1536×2288 或 1536×3536" },
    Entry { key: "{path} is not in the ASAR archive", cn: "ASAR 中不存在 {path}" },
    Entry { key: "Incomplete ASAR header: {error}", cn: "ASAR header 不完整：{error}" },
    Entry { key: "Invalid ASAR magic", cn: "ASAR magic 无效" },
    Entry { key: "Invalid ASAR header size: header={header}, json={json}", cn: "ASAR header 尺寸无效：header={header}, json={json}" },
    Entry { key: "Failed to read the ASAR index: {error}", cn: "读取 ASAR 索引失败：{error}" },
    Entry { key: "Failed to parse the ASAR index: {error}", cn: "解析 ASAR 索引失败：{error}" },
    Entry { key: "ASAR asset exceeds 24 MiB: {path}", cn: "ASAR asset 超过 24 MiB：{path}" },
    Entry { key: "ASAR offset overflow", cn: "ASAR offset 溢出" },
    Entry { key: "Failed to seek to the ASAR asset: {error}", cn: "定位 ASAR asset 失败：{error}" },
    Entry { key: "Failed to read the ASAR asset: {error}", cn: "读取 ASAR asset 失败：{error}" },
    Entry { key: "ASAR index depth or entry count limit exceeded", cn: "ASAR 索引层级或条目数超限" },

    Entry { key: "Could not find dsh or Node.js. Install Node.js and DeepSeek Harness (npx @deepseek-ai/dsh works too), or add the dsh directory to PATH and try again.", cn: "找不到可用的 dsh 或 Node.js。请先安装 Node.js 和 DeepSeek Harness（npx @deepseek-ai/dsh 也可以），或把 dsh 所在目录加入 PATH 后重试。" },
    Entry { key: "dsh plugin failed: {detail}", cn: "dsh plugin 失败：{detail}" },
    Entry { key: "A legacy patch row was found at the home level: {path}. Delete its session-agent-cat row and try again", cn: "检测到 home 级旧版补丁行：{path}。请先删除其中的 session-agent-cat 行后重试" },
    Entry { key: "A legacy install was detected; connecting will clean up the old entry in {path}", cn: "检测到旧版安装，连接时将自动清理 {path} 中的旧配置" },
    Entry { key: "DeepSeek Harness plugin {version} is installed", cn: "DeepSeek Harness 插件 {version} 已安装" },
    Entry { key: "Plugin version {installed} differs from the {expected} Agent Cat expects; reconnect to update", cn: "插件版本 {installed} 与 Agent Cat 期望的 {expected} 不一致，请重新连接以更新" },
    Entry { key: "The plugin installation is incomplete; reconnect to repair it", cn: "插件安装不完整；请重新连接以修复" },
    Entry { key: "The DeepSeek Harness plugin is not installed yet", cn: "尚未安装 DeepSeek Harness 插件" },
    Entry { key: "A legacy patch row was found at the home level: {path}. A home-level patch affects every profile; delete its session-agent-cat row and try again.", cn: "检测到 home 级旧版补丁行：{path}。home 级 patch 影响所有 profile，请先删除其中的 session-agent-cat 行后重试。" },
    Entry { key: "Failed to read the legacy plugin config {path}: {error}", cn: "读取旧版插件配置 {path} 失败：{error}" },
    Entry { key: "{path} is not UTF-8 text, so the legacy plugin entry cannot be cleaned automatically", cn: "{path} 不是 UTF-8 文本，无法自动清理其中的旧版插件配置" },
    Entry { key: "Failed to write {path}: {error}. Close the program that holds the file and try again", cn: "写入 {path} 失败：{error}。请关闭占用该文件的程序后重试" },
];

/// Stable tag for caches that store rendered text, so a language switch cannot
/// resurface messages translated for the previous language.
pub fn language_tag() -> &'static str {
    match language() {
        Lang::En => "en",
        Lang::Cn => "cn",
    }
}

/// Look up one message in an explicit language.
///
/// Tests call this instead of mutating the process-wide language, which would
/// race with every other test that renders a message.
pub fn t_in(lang: Lang, key: &'static str) -> &'static str {
    if lang == Lang::En {
        return key;
    }
    ENTRIES
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| entry.cn)
        .unwrap_or(key)
}

/// Look up one message in the active language. A key missing from the table is
/// returned unchanged, which keeps the English build readable even if a
/// translation is forgotten.
pub fn t(key: &'static str) -> &'static str {
    t_in(language(), key)
}

/// Substitute `{name}` placeholders in one message.
pub fn tr_in(lang: Lang, key: &'static str, parameters: &[(&str, String)]) -> String {
    let template = t_in(lang, key);
    if parameters.is_empty() {
        return template.to_string();
    }
    let mut output = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let end = start + end;
        let name = &rest[start + 1..end];
        output.push_str(&rest[..start]);
        match parameters.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => output.push_str(value),
            None => {
                output.push('{');
                output.push_str(name);
                output.push('}');
            }
        }
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    output
}

/// Look up one message in the active language and substitute `{name}`
/// placeholders.
pub fn tr(key: &'static str, parameters: &[(&str, String)]) -> String {
    tr_in(language(), key, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_returns_the_key_itself() {
        assert_eq!(
            t_in(Lang::En, "The pet window does not exist"),
            "The pet window does not exist"
        );
        assert_eq!(
            tr_in(
                Lang::En,
                "Failed to read {path}: {error}",
                &[("path", "/tmp/x".into()), ("error", "denied".into())]
            ),
            "Failed to read /tmp/x: denied"
        );
    }

    #[test]
    fn chinese_uses_the_table_and_keeps_placeholders() {
        assert_eq!(
            t_in(Lang::Cn, "The pet window does not exist"),
            "宠物窗口不存在"
        );
        assert_eq!(
            tr_in(
                Lang::Cn,
                "Failed to read {path}: {error}",
                &[("path", "/tmp/x".into()), ("error", "被拒绝".into())]
            ),
            "读取 /tmp/x 失败：被拒绝"
        );
    }

    #[test]
    fn unknown_keys_fall_back_to_the_english_sentence() {
        assert_eq!(
            t_in(Lang::Cn, "Some message nobody translated"),
            "Some message nobody translated"
        );
    }

    #[test]
    fn missing_parameters_keep_their_placeholder() {
        assert_eq!(
            tr_in(Lang::En, "Failed to read {path}: {error}", &[]),
            "Failed to read {path}: {error}"
        );
    }

    #[test]
    fn language_parsing_accepts_renderer_values() {
        assert_eq!(parse("cn"), Lang::Cn);
        assert_eq!(parse("zh-CN"), Lang::Cn);
        assert_eq!(parse("en"), Lang::En);
        assert_eq!(parse(""), Lang::En);
    }

    #[test]
    fn the_process_starts_in_english_and_only_changes_on_request() {
        // Never flips to `Cn` here: other tests render messages through the
        // process-wide language and assert English text.
        assert_eq!(language(), Lang::En);
        set_language(Lang::En);
        assert_eq!(language_tag(), "en");
    }
}
