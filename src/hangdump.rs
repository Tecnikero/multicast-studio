//! Vigilante de cuelgues: si la ventana deja de responder (Windows la marcaría «No responde»),
//! se escribe en el registro dónde está parado cada hilo de la app. Así un cuelgue en el PC de
//! cualquiera se puede diagnosticar con solo el registro.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_AMD64;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};

/// Ventana principal a vigilar (la pone la app en el primer fotograma).
pub static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);

/// Arranca el vigilante (una vez).
pub fn start() {
    std::thread::Builder::new()
        .name("vigilante-cuelgues".into())
        .spawn(|| {
            let mut dumped = false;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let h = HWND_MAIN.load(Ordering::Relaxed);
                if h == 0 {
                    continue;
                }
                let mut res = 0usize;
                let ok = unsafe { SendMessageTimeoutW(HWND(h as *mut _), WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 3000, Some(&mut res)) };
                if ok.0 != 0 {
                    if dumped {
                        crate::output::log_to_file("[CUELGUE] la ventana vuelve a responder");
                    }
                    dumped = false;
                    continue;
                }
                if !dumped {
                    dumped = true;
                    crate::output::log_to_file("[CUELGUE] la ventana no responde desde hace 3 s. Hilos:");
                    for l in dump_threads() {
                        crate::output::log_to_file(&l);
                    }
                }
            }
        })
        .ok();
}

/// Pila de cada hilo del proceso (salvo este), con nombre de función si hay símbolos.
pub fn dump_threads() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let proc = GetCurrentProcess();
        SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES);
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_string_lossy().to_string())).unwrap_or_default();
        let _ = SymInitializeW(proc, &windows::core::HSTRING::from(exe_dir), true);
        let me = GetCurrentThreadId();
        let pid = GetCurrentProcessId();
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return out };
        let mut te = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snap, &mut te).is_ok();
        while more {
            if te.th32OwnerProcessID == pid && te.th32ThreadID != me {
                out.extend(dump_one(proc, te.th32ThreadID));
            }
            more = Thread32Next(snap, &mut te).is_ok();
        }
        let _ = CloseHandle(snap);
        let _ = SymCleanup(proc);
    }
    out
}

unsafe fn dump_one(proc: HANDLE, tid: u32) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let Ok(th) = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, false, tid) else { return out };
        let name = GetThreadDescription(th).ok().map(|p| p.to_string().unwrap_or_default()).unwrap_or_default();
        if SuspendThread(th) == u32::MAX {
            let _ = CloseHandle(th);
            return out;
        }
        let mut ctx: CONTEXT = std::mem::zeroed();
        ctx.ContextFlags = CONTEXT_FULL_AMD64;
        let mut frames = Vec::new();
        if GetThreadContext(th, &mut ctx).is_ok() {
            let mut sf: STACKFRAME64 = std::mem::zeroed();
            sf.AddrPC.Offset = ctx.Rip;
            sf.AddrPC.Mode = AddrModeFlat;
            sf.AddrFrame.Offset = ctx.Rbp;
            sf.AddrFrame.Mode = AddrModeFlat;
            sf.AddrStack.Offset = ctx.Rsp;
            sf.AddrStack.Mode = AddrModeFlat;
            for _ in 0..48 {
                if !StackWalk64(IMAGE_FILE_MACHINE_AMD64.0 as u32, proc, th, &mut sf, &mut ctx as *mut _ as *mut _, None, Some(fta), Some(gmb), None).as_bool() || sf.AddrPC.Offset == 0 {
                    break;
                }
                frames.push(sf.AddrPC.Offset);
            }
        }
        ResumeThread(th);
        let _ = CloseHandle(th);
        // solo los marcos con nombre útil; los de Windows/egui de arriba bastan para ver la espera
        let lines: Vec<String> = frames.iter().take(22).map(|&a| symbol(proc, a)).collect();
        // hilos en reposo (esperando trabajo) no interesan: mostrar solo si hay algo de la app
        // interesan: la interfaz, y los hilos esperando un cerrojo o dentro de la app; los del
        // grupo de hilos de Windows en reposo no
        let idle = lines.iter().any(|l| l.contains("WaitForWorkViaWorkerFactory"));
        let relevant = name == "interfaz" || tid == main_thread() || lines.iter().any(|l| l.contains("WaitOnAddress") || l.contains("multicast_studio") || l.contains("parking_lot"));
        if std::env::var("MCS_HANG_ALL").is_ok() || (relevant && !idle) {
            out.push(format!("  hilo {tid} «{name}»:"));
            for l in lines {
                out.push(format!("    {l}"));
            }
        }
    }
    out
}

fn main_thread() -> u32 {
    MAIN_TID.load(Ordering::Relaxed) as u32
}
/// Hilo de la interfaz (para marcarlo aunque no tenga nombre).
pub static MAIN_TID: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn fta(p: HANDLE, a: u64) -> *mut core::ffi::c_void {
    unsafe { SymFunctionTableAccess64(p, a) }
}
unsafe extern "system" fn gmb(p: HANDLE, a: u64) -> u64 {
    unsafe { SymGetModuleBase64(p, a) }
}

unsafe fn symbol(proc: HANDLE, addr: u64) -> String {
    unsafe {
        #[repr(C)]
        struct Buf {
            info: SYMBOL_INFOW,
            name: [u16; 512],
        }
        let mut b: Buf = std::mem::zeroed();
        b.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
        b.info.MaxNameLen = 512;
        let mut disp = 0u64;
        let name = if SymFromAddrW(proc, addr, Some(&mut disp), &mut b.info).is_ok() {
            let p = b.info.Name.as_ptr();
            let len = (b.info.NameLen as usize).min(511);
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        } else {
            String::new()
        };
        let mut line: IMAGEHLP_LINEW64 = std::mem::zeroed();
        line.SizeOfStruct = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
        let mut ld = 0u32;
        let src = if SymGetLineFromAddrW64(proc, addr, &mut ld, &mut line).is_ok() && !line.FileName.is_null() {
            let f = line.FileName.to_string().unwrap_or_default();
            let short = f.rsplit(['\\', '/']).take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("/");
            format!(" ({short}:{})", line.LineNumber)
        } else {
            String::new()
        };
        let base = SymGetModuleBase64(proc, addr);
        // siempre el desplazamiento en el módulo: con el .pdb de esa versión se puede resolver después
        if name.is_empty() { format!("+{:#x}", addr - base) } else { format!("{name}{src} [+{:#x}]", addr - base) }
    }
}

#[cfg(test)]
mod tests {
    /// Un hilo que se queda bloqueado en un Mutex debe salir en el volcado con su función.
    #[test]
    fn dumps_a_blocked_thread() {
        let m = std::sync::Arc::new(parking_lot::Mutex::new(()));
        let g = m.lock();
        let m2 = m.clone();
        let h = std::thread::Builder::new().name("prueba-bloqueada".into()).spawn(move || {
            let _x = m2.lock();
        }).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let lines = super::dump_threads();
        drop(g);
        let _ = h.join();
        let text = lines.join("\n");
        println!("{text}");
        assert!(text.contains("prueba-bloqueada"), "no salió el hilo bloqueado");
    }
}
