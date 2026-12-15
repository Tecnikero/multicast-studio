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

/// Lee el teclado directamente de Windows mientras se asigna un atajo: egui no distingue el
/// teclado numérico de los números de arriba (y Windows sí), ni ve F13-F24 o teclas multimedia.
#[derive(Default)]
pub struct KeyProbe {
    prev: Vec<bool>,
}

impl KeyProbe {
    fn down(vk: u32) -> bool {
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
    }
    fn usable(vk: u32) -> bool {
        // fuera: ratón, Mayús/Ctrl/Alt (y sus versiones izquierda/derecha) y Windows
        !matches!(vk, 0x01..=0x07 | 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
    }
    /// Toma el estado actual (para no capturar una tecla que ya estaba pulsada).
    pub fn reset(&mut self) {
        self.prev = (0..256).map(Self::down).collect();
    }
    /// Tecla recién pulsada con sus modificadores: (vk, ctrl, alt, mayús).
    pub fn poll(&mut self) -> Option<(u32, bool, bool, bool)> {
        if self.prev.len() != 256 {
            self.reset();
            return None;
        }
        let mut hit = None;
        for vk in 0..256u32 {
            let d = Self::down(vk);
            if d && !self.prev[vk as usize] && Self::usable(vk) && hit.is_none() {
                hit = Some(vk);
            }
            self.prev[vk as usize] = d;
        }
        hit.map(|vk| (vk, Self::down(0x11), Self::down(0x12), Self::down(0x10)))
    }
}

/// Nombre de la tecla según la distribución de teclado de Windows (p. ej. «Ñ», «º»).
fn windows_key_name(vk: u32) -> Option<String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyNameTextW, MAPVK_VK_TO_VSC, MapVirtualKeyW};
    unsafe {
        let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
        if sc == 0 {
            return None;
        }
        let mut buf = [0u16; 64];
        let n = GetKeyNameTextW((sc << 16) as i32, &mut buf);
        (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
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
        0x60..=0x69 => format!("Num {}", v - 0x60),
        0x6A => "Num *".into(),
        0x6B => "Num +".into(),
        0x6D => "Num -".into(),
        0x6E => "Num .".into(),
        0x6F => "Num /".into(),
        0x0D => "Intro".into(),
        0x09 => "Tab".into(),
        0x13 => "Pausa".into(),
        0x14 => "Bloq Mayús".into(),
        0x90 => "Bloq Num".into(),
        0x91 => "Bloq Despl".into(),
        0x2C => "Impr Pant".into(),
        0xAD => "Silenciar (multimedia)".into(),
        0xAE => "Bajar volumen".into(),
        0xAF => "Subir volumen".into(),
        0xB0 => "Siguiente pista".into(),
        0xB1 => "Pista anterior".into(),
        0xB3 => "Reproducir/Pausa".into(),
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
        _ => windows_key_name(v).unwrap_or_else(|| format!("tecla {v:#04x}")),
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

        // teclado numérico: la captura lo distingue de los números de arriba y el atajo funciona
        let mut probe = KeyProbe::default();
        probe.reset();
        unsafe { SendInput(&[key(0x11, false), key(0x12, false), key(0x61, false)], std::mem::size_of::<INPUT>() as i32) };
        std::thread::sleep(std::time::Duration::from_millis(50));
        let hit = probe.poll();
        unsafe { SendInput(&[key(0x61, true), key(0x12, true), key(0x11, true)], std::mem::size_of::<INPUT>() as i32) };
        assert_eq!(hit, Some((0x61, true, true, false)), "captura del teclado numérico");
        h.set(&[Hotkey { action: HotkeyAction::Stream, ctrl: true, alt: true, shift: false, key: 0x61 }]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(h.failed.lock().is_empty(), "no se pudo registrar Ctrl+Alt+Num 1");
        let seq = [key(0x11, false), key(0x12, false), key(0x61, false), key(0x61, true), key(0x12, true), key(0x11, true)];
        unsafe { SendInput(&seq, std::mem::size_of::<INPUT>() as i32) };
        let mut got = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            got.extend(h.poll());
            if !got.is_empty() {
                break;
            }
        }
        assert_eq!(got, vec![HotkeyAction::Stream], "atajo con el teclado numérico");
    }

    #[test]
    fn labels() {
        let k = Hotkey { action: HotkeyAction::Stream, ctrl: true, alt: false, shift: true, key: 0x70 };
        assert_eq!(label(&k), "Ctrl+Mayús+F1");
        assert_eq!(label(&Hotkey { key: 0x61, ctrl: false, shift: false, ..k }), "Num 1");
    }
}
