//! Atajos de teclado globales (RegisterHotKey): funcionan aunque la ventana no tenga el foco,
//! por ejemplo jugando a pantalla completa. Un hilo propio con su cola de mensajes.

use crate::config::{Hotkey, HotkeyAction};
use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY};

pub struct Hotkeys {
    thread_id: u32,
    want: Arc<Mutex<Vec<Hotkey>>>,
    /// Índices de `want` que Windows no dejó registrar (otro programa ya usa la combinación).
    pub failed: Arc<Mutex<Vec<usize>>>,
    rx: Receiver<HotkeyAction>,
}

impl Hotkeys {
    pub fn start(notify: impl Fn() + Send + 'static) -> Self {
        let want: Arc<Mutex<Vec<Hotkey>>> = Arc::default();
        let failed: Arc<Mutex<Vec<usize>>> = Arc::default();
        let (tx, rx): (Sender<HotkeyAction>, Receiver<HotkeyAction>) = unbounded();
        let (tid_tx, tid_rx) = crossbeam_channel::bounded(1);
        {
            let (want, failed) = (want.clone(), failed.clone());
            std::thread::Builder::new()
                .name("atajos".into())
                .spawn(move || unsafe {
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // crea la cola del hilo
                    let _ = tid_tx.send(GetCurrentThreadId());
                    let mut registered: Vec<(i32, HotkeyAction)> = Vec::new();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        if msg.message == WM_APP {
                            for (id, _) in registered.drain(..) {
                                let _ = UnregisterHotKey(None, id);
                            }
                            let list = want.lock().clone();
                            let mut bad = Vec::new();
                            for (i, k) in list.iter().enumerate() {
                                if k.key == 0 {
                                    continue;
                                }
                                let mut m = MOD_NOREPEAT;
                                if k.ctrl {
                                    m |= MOD_CONTROL;
                                }
                                if k.alt {
                                    m |= MOD_ALT;
                                }
                                if k.shift {
                                    m |= MOD_SHIFT;
                                }
                                let id = i as i32 + 1;
                                if RegisterHotKey(None, id, HOT_KEY_MODIFIERS(m.0), k.key).is_ok() {
                                    registered.push((id, k.action));
                                } else {
                                    bad.push(i);
                                }
                            }
                            *failed.lock() = bad;
                            notify();
                        } else if msg.message == WM_HOTKEY {
                            if let Some((_, a)) = registered.iter().find(|(id, _)| *id as usize == msg.wParam.0) {
                                let _ = tx.send(*a);
                                notify();
                            }
                        }
                    }
                })
                .expect("no se pudo crear el hilo de atajos");
        }
        let thread_id = tid_rx.recv().unwrap_or(0);
        Self { thread_id, want, failed, rx }
    }

    /// Cambia los atajos registrados.
    pub fn set(&self, keys: &[Hotkey]) {
        *self.want.lock() = keys.to_vec();
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_APP, WPARAM(0), LPARAM(0));
        }
    }

    pub fn poll(&self) -> Vec<HotkeyAction> {
        self.rx.try_iter().collect()
    }
}

/// Código de tecla virtual de Windows para una tecla de egui (None = no se puede usar).
pub fn vk_of(k: eframe::egui::Key) -> Option<u32> {
    use eframe::egui::Key::*;
    let letters = [A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z];
    if let Some(i) = letters.iter().position(|x| *x == k) {
        return Some(0x41 + i as u32);
    }
    let nums = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
    if let Some(i) = nums.iter().position(|x| *x == k) {
        return Some(0x30 + i as u32);
    }
    let fs = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20, F21, F22, F23, F24];
    if let Some(i) = fs.iter().position(|x| *x == k) {
        return Some(0x70 + i as u32);
    }
    Some(match k {
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Insert => 0x2D,
        Delete => 0x2E,
        Plus | Equals => 0xBB,
        Comma => 0xBC,
        Minus => 0xBD,
        Period => 0xBE,
        _ => return None,
    })
}

/// Texto de una combinación, p. ej. «Ctrl+Mayús+F1».
pub fn label(k: &Hotkey) -> String {
    if k.key == 0 {
        return "Ninguno".into();
    }
    let mut s = String::new();
    if k.ctrl {
        s += "Ctrl+";
    }
    if k.alt {
        s += "Alt+";
    }
    if k.shift {
        s += "Mayús+";
    }
    let v = k.key;
    let name = match v {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(v).map(String::from).unwrap_or_default(),
        0x70..=0x87 => format!("F{}", v - 0x6F),
        0x20 => "Espacio".into(),
        0x21 => "RePág".into(),
        0x22 => "AvPág".into(),
        0x23 => "Fin".into(),
        0x24 => "Inicio".into(),
        0x25 => "←".into(),
        0x26 => "↑".into(),
        0x27 => "→".into(),
        0x28 => "↓".into(),
        0x2D => "Insert".into(),
        0x2E => "Supr".into(),
        0xBB => "+".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        _ => format!("tecla {v}"),
    };
    s + &name
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY};

    fn key(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } },
        }
    }

    /// Registra Ctrl+Alt+Mayús+F24 (nadie la usa), simula la pulsación y espera la acción.
    #[test]
    #[ignore]
    fn global_hotkey_fires() {
        let h = Hotkeys::start(|| {});
        h.set(&[Hotkey { action: HotkeyAction::Record, ctrl: true, alt: true, shift: true, key: 0x87 }]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(h.failed.lock().is_empty(), "no se pudo registrar");
        let seq = [key(0x11, false), key(0x12, false), key(0x10, false), key(0x87, false), key(0x87, true), key(0x10, true), key(0x12, true), key(0x11, true)];
        unsafe { SendInput(&seq, std::mem::size_of::<INPUT>() as i32) };
        let mut got = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            got.extend(h.poll());
            if !got.is_empty() {
                break;
            }
        }
        assert_eq!(got, vec![HotkeyAction::Record]);
    }

    #[test]
    fn labels() {
        let k = Hotkey { action: HotkeyAction::Stream, ctrl: true, alt: false, shift: true, key: 0x70 };
        assert_eq!(label(&k), "Ctrl+Mayús+F1");
        assert_eq!(vk_of(eframe::egui::Key::M), Some(0x4D));
    }
}
