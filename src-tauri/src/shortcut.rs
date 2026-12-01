//! Own RegisterHotKey and its message queue on one thread. Registration is
//! opt-in, and replacement is transactional so conflicts preserve the old key.
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_QUIT,
};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

const CONFIG_MESSAGE: u32 = WM_APP + 51;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub enabled: bool,
    pub combination: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            combination: "Ctrl+X".into(),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Status {
    #[serde(flatten)]
    settings: Settings,
    error: Option<String>,
    #[serde(skip)]
    generation: u64,
}

#[derive(Debug, PartialEq)]
struct Shortcut {
    modifiers: u32,
    key: u32,
    combination: String,
}

fn parse(value: &str) -> Result<Shortcut, String> {
    let tokens: Vec<_> = value.split('+').map(str::trim).collect();
    if tokens.len() < 2 || tokens.len() > 4 {
        return Err("请选择至少一个修饰键和一个字母、数字或 F1–F11".into());
    }
    let mut modifiers = 0;
    for token in &tokens[..tokens.len() - 1] {
        let flag = match token.to_ascii_lowercase().as_str() {
            "ctrl" => MOD_CONTROL.0,
            "alt" => MOD_ALT.0,
            "shift" => MOD_SHIFT.0,
            _ => return Err("仅支持 Ctrl、Alt、Shift 修饰键".into()),
        };
        if modifiers & flag != 0 {
            return Err("修饰键不能重复".into());
        }
        modifiers |= flag;
    }
    let key = tokens.last().unwrap().to_ascii_uppercase();
    let vk = if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        u32::from(key.as_bytes()[0])
    } else if let Some(number) = key.strip_prefix('F').and_then(|v| v.parse::<u32>().ok()) {
        if !(1..=11).contains(&number) {
            return Err("功能键支持 F1–F11（F12 为系统保留键）".into());
        }
        0x70 + number - 1
    } else {
        return Err("主键仅支持字母、数字或 F1–F11".into());
    };
    let mut parts = Vec::new();
    for (flag, label) in [
        (MOD_CONTROL.0, "Ctrl"),
        (MOD_ALT.0, "Alt"),
        (MOD_SHIFT.0, "Shift"),
    ] {
        if modifiers & flag != 0 {
            parts.push(label.to_string());
        }
    }
    parts.push(key);
    Ok(Shortcut {
        modifiers,
        key: vk,
        combination: parts.join("+"),
    })
}

fn load() -> Settings {
    let read = || -> Option<Settings> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\WinControlCenter")
            .ok()?;
        let json: String = key.get_value("ShortcutSettings").ok()?;
        let mut settings: Settings = serde_json::from_str(&json).ok()?;
        settings.combination = parse(&settings.combination).ok()?.combination;
        Some(settings)
    };
    read().unwrap_or_default()
}

fn save(settings: &Settings) -> Result<(), String> {
    let json = serde_json::to_string(settings).map_err(|e| e.to_string())?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\WinControlCenter")
        .map_err(|e| e.to_string())?;
    // One value keeps enabled and combination consistent across restarts.
    key.set_value("ShortcutSettings", &json)
        .map_err(|e| format!("无法保存快捷键：{e}"))
}

struct Registration(i32);
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = unsafe { UnregisterHotKey(HWND::default(), self.0) };
    }
}

fn register(shortcut: &Shortcut, id: i32) -> Result<Registration, String> {
    unsafe {
        RegisterHotKey(
            HWND::default(),
            id,
            HOT_KEY_MODIFIERS(shortcut.modifiers | MOD_NOREPEAT.0),
            shortcut.key,
        )
    }
    .map_err(|e| {
        format!(
            "无法启用 {}，可能已被其他程序或系统占用：{e}",
            shortcut.combination
        )
    })?;
    Ok(Registration(id))
}

struct Configuration<R> {
    settings: Settings,
    registration: Option<R>,
}

impl<R> Configuration<R> {
    fn update(
        &mut self,
        mut desired: Settings,
        register: impl FnOnce(&Shortcut) -> Result<R, String>,
        persist: impl FnOnce(&Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        let shortcut = parse(&desired.combination)?;
        desired.combination = shortcut.combination.clone();
        let replacing = desired.enabled
            && (self.registration.is_none() || self.settings.combination != desired.combination);
        // Acquire first; on conflict the existing registration remains intact.
        let replacement = if replacing {
            Some(register(&shortcut)?)
        } else {
            None
        };
        // If saving fails, dropping replacement releases only the proposed key.
        persist(&desired)?;
        if replacing || !desired.enabled {
            self.registration = replacement;
        }
        self.settings = desired;
        Ok(())
    }
}

struct Change {
    settings: Settings,
    reply: tokio::sync::oneshot::Sender<Result<Status, String>>,
}

pub struct ShortcutState {
    thread_id: u32,
    tx: mpsc::SyncSender<Change>,
    status: Arc<Mutex<Status>>,
}

impl ShortcutState {
    pub fn new(activate: impl Fn(u64) + Send + 'static) -> Result<Self, String> {
        let desired = load();
        let status = Arc::new(Mutex::new(Status {
            settings: desired.clone(),
            error: None,
            generation: 0,
        }));
        let shared = status.clone();
        let (tx, rx) = mpsc::sync_channel::<Change>(8);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("global-shortcut".into())
            .spawn(move || {
                let mut msg = MSG::default();
                unsafe {
                    PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_NOREMOVE);
                }
                let thread_id = unsafe { GetCurrentThreadId() };
                let mut next_id = 1;
                let mut config = Configuration {
                    settings: Settings::default(),
                    registration: None,
                };
                let startup = config.update(
                    desired.clone(),
                    |shortcut| register(shortcut, next_id),
                    |_| Ok(()),
                );
                {
                    let mut state = shared.lock().unwrap();
                    if let Err(error) = startup {
                        config.settings = Settings {
                            enabled: false,
                            ..desired
                        };
                        state.error = Some(error);
                    }
                    state.settings = config.settings.clone();
                }
                if ready_tx.send(thread_id).is_err() {
                    return;
                }
                loop {
                    let result = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) }.0;
                    if result <= 0 {
                        break;
                    }
                    if msg.message == CONFIG_MESSAGE {
                        while let Ok(change) = rx.try_recv() {
                            if change.reply.is_closed() {
                                continue;
                            }
                            next_id = if next_id >= 0xbfff { 1 } else { next_id + 1 };
                            let result = config.update(
                                change.settings,
                                |shortcut| register(shortcut, next_id),
                                save,
                            );
                            let response = {
                                let mut state = shared.lock().unwrap();
                                state.settings = config.settings.clone();
                                state.generation = state.generation.wrapping_add(1);
                                state.error = result.as_ref().err().cloned();
                                result.map(|_| state.clone())
                            };
                            let _ = change.reply.send(response);
                        }
                    } else if msg.message == WM_HOTKEY
                        && config.settings.enabled
                        && config
                            .registration
                            .as_ref()
                            .is_some_and(|key| key.0 == msg.wParam.0 as i32)
                    {
                        let generation = shared.lock().unwrap().generation;
                        activate(generation);
                    }
                }
                // Unregister on the same thread, before it exits.
                drop(config);
                let mut state = shared.lock().unwrap();
                state.settings.enabled = false;
                state.generation = state.generation.wrapping_add(1);
            })
            .map_err(|e| e.to_string())?;
        let thread_id = ready_rx.recv().map_err(|e| e.to_string())?;
        Ok(Self {
            thread_id,
            tx,
            status,
        })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        let state = self.status.lock().unwrap();
        state.settings.enabled && state.generation == generation
    }

    pub async fn set(&self, settings: Settings) -> Result<Status, String> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.tx
            .try_send(Change { settings, reply })
            .map_err(|_| "快捷键服务忙，请稍后重试".to_string())?;
        unsafe { PostThreadMessageW(self.thread_id, CONFIG_MESSAGE, WPARAM(0), LPARAM(0)) }
            .map_err(|e| e.to_string())?;
        response.await.map_err(|_| "快捷键服务已停止".to_string())?
    }
}

impl Drop for ShortcutState {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    struct TestKey(Rc<Cell<usize>>);
    impl Drop for TestKey {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }
    fn key(count: &Rc<Cell<usize>>) -> TestKey {
        count.set(count.get() + 1);
        TestKey(count.clone())
    }
    fn settings(enabled: bool, combination: &str) -> Settings {
        Settings {
            enabled,
            combination: combination.into(),
        }
    }

    #[test]
    fn default_and_editing_disabled_key_never_register() {
        assert_eq!(Settings::default(), settings(false, "Ctrl+X"));
        let mut config = Configuration::<()> {
            settings: Settings::default(),
            registration: None,
        };
        for combination in ["Ctrl+X", "Ctrl+Alt+K"] {
            config
                .update(
                    settings(false, combination),
                    |_| panic!("must not register"),
                    |_| Ok(()),
                )
                .unwrap();
            assert!(config.registration.is_none());
        }
    }
    #[test]
    fn explicit_enable_registers_and_disable_releases() {
        let count = Rc::new(Cell::new(0));
        let mut config = Configuration {
            settings: Settings::default(),
            registration: None,
        };
        config
            .update(settings(true, "Ctrl+X"), |_| Ok(key(&count)), |_| Ok(()))
            .unwrap();
        assert_eq!(count.get(), 1);
        config
            .update(
                settings(false, "Ctrl+X"),
                |_| panic!("must not register"),
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(count.get(), 0);
    }
    #[test]
    fn conflict_or_save_failure_preserves_existing_key() {
        let count = Rc::new(Cell::new(0));
        let mut config = Configuration {
            settings: Settings::default(),
            registration: None,
        };
        config
            .update(settings(true, "Ctrl+X"), |_| Ok(key(&count)), |_| Ok(()))
            .unwrap();
        assert!(config
            .update(
                settings(true, "Ctrl+K"),
                |_| Err("occupied".into()),
                |_| panic!("must not persist")
            )
            .is_err());
        assert_eq!(config.settings, settings(true, "Ctrl+X"));
        assert!(config
            .update(
                settings(true, "Ctrl+K"),
                |_| Ok(key(&count)),
                |_| Err("read only".into())
            )
            .is_err());
        assert_eq!(count.get(), 1);
        assert_eq!(config.settings, settings(true, "Ctrl+X"));
        config
            .update(
                settings(true, "Ctrl+Alt+K"),
                |_| Ok(key(&count)),
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(count.get(), 1);
        assert_eq!(config.settings, settings(true, "Ctrl+Alt+K"));
        drop(config);
        assert_eq!(count.get(), 0);
    }
    #[test]
    fn parser_normalizes_and_rejects_unmodified_or_reserved_keys() {
        assert_eq!(parse("shift+ctrl+z").unwrap().combination, "Ctrl+Shift+Z");
        assert_eq!(parse("Alt+F11").unwrap().key, 0x7a);
        for invalid in [
            "Z",
            "Ctrl",
            "Ctrl+Ctrl+X",
            "Ctrl+F12",
            "Ctrl+F0",
            "Win+Z",
            "Ctrl+Space",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }
}
