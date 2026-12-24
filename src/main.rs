#![windows_subsystem = "windows"]

use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("index.html");
const DEFAULT_COVER_PNG: &[u8] = include_bytes!("n0play.png");
const TRAY_ICON_PNG: &[u8] = include_bytes!("n0play_32.png");
const DEFAULT_PORT: u16 = 8765;
const STREAM_BUF_SIZE: usize = 64 * 1024;
const CFG_NAME: &str = "n0play.cfg";
const LEGACY_CFG_NAME: &str = "liteplayer.cfg";
const CREATE_NO_WINDOW: u32 = 0x08000000;

struct Track {
    id: String,
    path: PathBuf,
    name: String,
    dir: String,
    ext: String,
    size: u64,
}

struct Library {
    folders: Vec<PathBuf>,
    active: Option<PathBuf>,
    tracks: Vec<Track>,
}

struct State {
    lib: RwLock<Library>,
    cfg_path: PathBuf,
    cache_dir: PathBuf,
    transcode_lock: Mutex<()>,
    shutdown: AtomicBool,
    port: u16,
    url: String,
}

// ============================================================
// Minimal Win32 FFI for System Tray Icon (zero external crates)
// ============================================================
#[allow(non_snake_case, non_camel_case_types, dead_code)]
mod tray {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    type HWND = *mut c_void;
    type HINSTANCE = *mut c_void;
    type HICON = *mut c_void;
    type HMENU = *mut c_void;
    type HBRUSH = *mut c_void;
    type WPARAM = usize;
    type LPARAM = isize;
    type LRESULT = isize;
    type UINT = u32;
    type DWORD = u32;
    type BOOL = i32;
    type WNDPROC = extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT;

    const WM_USER: UINT = 0x0400;
    const WM_TRAY: UINT = WM_USER + 1;
    const WM_DESTROY: UINT = 0x0002;
    const WM_CLOSE: UINT = 0x0010;
    const WM_QUIT: UINT = 0x0012;
    const WM_COMMAND: UINT = 0x0111;
    const WM_LBUTTONDBLCLK: UINT = 0x0203;
    const WM_RBUTTONUP: UINT = 0x0205;

    const NIM_ADD: DWORD = 0x00000000;
    const NIM_DELETE: DWORD = 0x00000002;
    const NIF_MESSAGE: UINT = 0x00000001;
    const NIF_ICON: UINT = 0x00000002;
    const NIF_TIP: UINT = 0x00000004;

    const MF_STRING: UINT = 0x00000000;
    const MF_SEPARATOR: UINT = 0x00000800;
    const TPM_BOTTOMALIGN: UINT = 0x0020;
    const TPM_LEFTALIGN: UINT = 0x0000;
    const TPM_RIGHTBUTTON: UINT = 0x0002;

    const IDI_APPLICATION: *const u16 = 32512 as *const u16;
    const CMD_OPEN: usize = 1001;
    const CMD_ADD_FOLDER: usize = 1002;
    const CMD_QUIT: usize = 1003;

    #[repr(C)]
    struct WNDCLASSW {
        style: UINT,
        lpfnWndProc: WNDPROC,
        cbClsExtra: i32,
        cbWndExtra: i32,
        hInstance: HINSTANCE,
        hIcon: HICON,
        hCursor: HICON,
        hbrBackground: HBRUSH,
        lpszMenuName: *const u16,
        lpszClassName: *const u16,
    }

    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: UINT,
        wParam: WPARAM,
        lParam: LPARAM,
        time: DWORD,
        pt: POINT,
    }

    #[repr(C)]
    struct NOTIFYICONDATAW {
        cbSize: DWORD,
        hWnd: HWND,
        uID: UINT,
        uFlags: UINT,
        uCallbackMessage: UINT,
        hIcon: HICON,
        szTip: [u16; 128],
        dwState: DWORD,
        dwStateMask: DWORD,
        szInfo: [u16; 256],
        uTimeoutOrVersion: UINT,
        szInfoTitle: [u16; 64],
        dwInfoFlags: DWORD,
        guidItem: [u8; 16],
        hBalloonIcon: HICON,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> HINSTANCE;
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(lpWndClass: *const WNDCLASSW) -> u16;
        fn CreateWindowExW(
            dwExStyle: DWORD,
            lpClassName: *const u16,
            lpWindowName: *const u16,
            dwStyle: DWORD,
            X: i32,
            Y: i32,
            nWidth: i32,
            nHeight: i32,
            hWndParent: HWND,
            hMenu: HMENU,
            hInstance: HINSTANCE,
            lpParam: *mut c_void,
        ) -> HWND;
        fn DefWindowProcW(hwnd: HWND, msg: UINT, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
        fn DestroyWindow(hwnd: HWND) -> BOOL;
        fn PostQuitMessage(nExitCode: i32);
        fn PostMessageW(hwnd: HWND, msg: UINT, wParam: WPARAM, lParam: LPARAM) -> BOOL;
        fn GetMessageW(lpMsg: *mut MSG, hwnd: HWND, min: UINT, max: UINT) -> BOOL;
        fn TranslateMessage(lpMsg: *const MSG) -> BOOL;
        fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
        fn LoadIconW(hInstance: HINSTANCE, lpIconName: *const u16) -> HICON;
        fn CreateIconFromResourceEx(
            presbits: *const u8,
            dwResSize: DWORD,
            fIcon: BOOL,
            dwVer: DWORD,
            cxDesired: i32,
            cyDesired: i32,
            Flags: UINT,
        ) -> HICON;
        fn DestroyIcon(hIcon: HICON) -> BOOL;
        fn CreatePopupMenu() -> HMENU;
        fn AppendMenuW(hMenu: HMENU, uFlags: UINT, uIDNewItem: usize, lpNewItem: *const u16) -> BOOL;
        fn TrackPopupMenu(
            hMenu: HMENU,
            uFlags: UINT,
            x: i32,
            y: i32,
            nReserved: i32,
            hwnd: HWND,
            prcRect: *const c_void,
        ) -> BOOL;
        fn DestroyMenu(hMenu: HMENU) -> BOOL;
        fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        fn GetCursorPos(lpPoint: *mut POINT) -> BOOL;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(dwMessage: DWORD, lpData: *const NOTIFYICONDATAW) -> BOOL;
    }

    static mut TRAY_STATE: Option<*const State> = None;
    static mut TRAY_HWND: usize = 0;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn request_close() {
        unsafe {
            let h = TRAY_HWND as HWND;
            if !h.is_null() {
                PostMessageW(h, WM_CLOSE, 0, 0);
            }
        }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_TRAY => {
                    let event = (lparam & 0xFFFF) as UINT;
                    if event == WM_LBUTTONDBLCLK {
                        if let Some(st) = TRAY_STATE {
                            open_browser(&(*st).url);
                        }
                    } else if event == WM_RBUTTONUP {
                        let menu = CreatePopupMenu();
                        let s_open = wide("Open n0play");
                        let s_folder = wide("Add folder...");
                        let s_quit = wide("Quit");
                        AppendMenuW(menu, MF_STRING, CMD_OPEN, s_open.as_ptr());
                        AppendMenuW(menu, MF_STRING, CMD_ADD_FOLDER, s_folder.as_ptr());
                        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                        AppendMenuW(menu, MF_STRING, CMD_QUIT, s_quit.as_ptr());

                        let mut pt = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        SetForegroundWindow(hwnd);
                        TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            ptr::null(),
                        );
                        DestroyMenu(menu);
                    }
                    0
                }
                WM_COMMAND => {
                    let cmd = wparam & 0xFFFF;
                    if let Some(st) = TRAY_STATE {
                        match cmd {
                            CMD_OPEN => open_browser(&(*st).url),
                            CMD_ADD_FOLDER => {
                                let st_ref = &*st;
                                if let Some(folder) = pick_folder_native() {
                                    add_and_select_folder(st_ref, folder);
                                    open_browser(&st_ref.url);
                                }
                            }
                            CMD_QUIT => {
                                (*st).shutdown.store(true, Ordering::SeqCst);
                                let _ = TcpStream::connect(("127.0.0.1", (*st).port));
                                DestroyWindow(hwnd);
                            }
                            _ => {}
                        }
                    }
                    0
                }
                WM_CLOSE => {
                    DestroyWindow(hwnd);
                    0
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub fn run_tray_loop(state: Arc<State>) {
        unsafe {
            let state_ptr = Arc::as_ptr(&state);
            TRAY_STATE = Some(state_ptr);

            let hinst = GetModuleHandleW(ptr::null());
            let class_name = wide("n0playTrayClass");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: wnd_proc,
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let title = wide("n0play");
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null_mut(),
            );
            TRAY_HWND = hwnd as usize;

            let mut tip = [0u16; 128];
            let tip_str = format!("n0play ({})", state.port);
            for (i, u) in tip_str.encode_utf16().take(127).enumerate() {
                tip[i] = u;
            }

            let custom_icon = CreateIconFromResourceEx(
                TRAY_ICON_PNG.as_ptr(),
                TRAY_ICON_PNG.len() as DWORD,
                1,
                0x00030000,
                32,
                32,
                0,
            );
            let hicon = if !custom_icon.is_null() {
                custom_icon
            } else {
                LoadIconW(ptr::null_mut(), IDI_APPLICATION)
            };

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as DWORD;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = hicon;
            nid.szTip = tip;
            Shell_NotifyIconW(NIM_ADD, &nid);

            let mut msg = std::mem::zeroed::<MSG>();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_QUIT {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            Shell_NotifyIconW(NIM_DELETE, &nid);
            if !custom_icon.is_null() {
                DestroyIcon(custom_icon);
            }
            TRAY_HWND = 0;
            TRAY_STATE = None;
        }
    }
}

#[link(name = "shlwapi")]
extern "system" {
    fn StrCmpLogicalW(psz1: *const u16, psz2: *const u16) -> i32;
}

fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let wa: Vec<u16> = a.encode_utf16().chain(std::iter::once(0)).collect();
    let wb: Vec<u16> = b.encode_utf16().chain(std::iter::once(0)).collect();
    let r = unsafe { StrCmpLogicalW(wa.as_ptr(), wb.as_ptr()) };
    if r < 0 {
        std::cmp::Ordering::Less
    } else if r > 0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

fn fnv1a_id(rel_path: &str, size: u64) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in rel_path.to_lowercase().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for b in size.to_le_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn norm_path_key(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn is_audio_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "flac" | "wav" | "ogg" | "opus" | "m4a" | "aac" | "webm" | "wma"
    )
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "opus" => "audio/ogg; codecs=opus",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "webm" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn scan_dir_recursive(root: &Path, current: &Path, out: &mut Vec<Track>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            scan_dir_recursive(root, &path, out);
        } else if ft.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if !is_audio_ext(&ext) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled")
                .to_string();
            let dir = path
                .parent()
                .and_then(|p| p.strip_prefix(root).ok())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.to_string_lossy().into_owned());
            let id = fnv1a_id(&rel, size);
            out.push(Track {
                id,
                path,
                name,
                dir,
                ext,
                size,
            });
        }
    }
}

fn scan_folder(folder: &Path) -> Vec<Track> {
    let mut tracks = Vec::new();
    scan_dir_recursive(folder, folder, &mut tracks);
    tracks.sort_by(|a, b| {
        natural_cmp(&a.dir, &b.dir)
            .then_with(|| natural_cmp(&a.name, &b.name))
            .then_with(|| natural_cmp(&a.ext, &b.ext))
    });
    tracks
}

fn save_cfg(cfg_path: &Path, folders: &[PathBuf], active: Option<&Path>) {
    let mut text = String::new();
    if let Some(a) = active {
        text.push_str("active=");
        text.push_str(&a.to_string_lossy());
        text.push('\n');
    }
    for f in folders {
        text.push_str(&f.to_string_lossy());
        text.push('\n');
    }
    let _ = fs::write(cfg_path, text.as_bytes());
}

fn load_cfg(cfg_path: &Path, legacy_cfg_path: &Path) -> (Vec<PathBuf>, Option<PathBuf>) {
    let text = fs::read_to_string(cfg_path)
        .or_else(|_| fs::read_to_string(legacy_cfg_path))
        .unwrap_or_default();
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut active: Option<PathBuf> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("active=") {
            let p = PathBuf::from(rest.trim());
            if p.is_dir() {
                active = Some(p);
            }
            continue;
        }
        let p = PathBuf::from(line);
        if p.is_dir() {
            let key = norm_path_key(&p);
            if !folders.iter().any(|existing| norm_path_key(existing) == key) {
                folders.push(p);
            }
        }
    }

    if let Some(ref a) = active {
        let akey = norm_path_key(a);
        if !folders.iter().any(|existing| norm_path_key(existing) == akey) {
            folders.insert(0, a.clone());
        }
    } else {
        active = folders.first().cloned();
    }

    (folders, active)
}

fn pick_folder_native() -> Option<PathBuf> {
    let script = "\
Add-Type -AssemblyName System.Windows.Forms; \
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
$d = New-Object System.Windows.Forms.FolderBrowserDialog; \
$d.Description = 'Select a music folder'; \
$d.ShowNewFolderButton = $false; \
$f = New-Object System.Windows.Forms.Form; \
$f.TopMost = $true; \
if ($d.ShowDialog($f) -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.SelectedPath } \
$f.Dispose();";

    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-STA",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if s.is_empty() {
        return None;
    }
    let p = PathBuf::from(s);
    if p.is_dir() {
        Some(p)
    } else {
        None
    }
}

fn open_browser(url: &str) {
    let _ = Command::new("cmd")
        .args(["/c", "start", "", url])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn read_be32(b: &[u8]) -> u32 {
    ((b[0] as u32) << 24) | ((b[1] as u32) << 16) | ((b[2] as u32) << 8) | (b[3] as u32)
}

fn read_syncsafe(b: &[u8]) -> u32 {
    (((b[0] & 0x7F) as u32) << 21)
        | (((b[1] & 0x7F) as u32) << 14)
        | (((b[2] & 0x7F) as u32) << 7)
        | ((b[3] & 0x7F) as u32)
}

// ============================================================
// Cover Art Extractors: FLAC, ID3v2 (MP3), MP4/M4A (covr)
// ============================================================
fn extract_flac_picture(file: &mut File) -> Option<(&'static str, Vec<u8>)> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }
    let mut hdr = [0u8; 4];
    while file.read_exact(&mut hdr).is_ok() {
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        let block_len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | (hdr[3] as usize);
        if block_type == 6 && block_len > 32 && block_len < 8 * 1024 * 1024 {
            let mut data = vec![0u8; block_len];
            file.read_exact(&mut data).ok()?;
            let mut pos = 4usize;
            if pos + 4 > data.len() {
                return None;
            }
            let mime_len = read_be32(&data[pos..pos + 4]) as usize;
            pos += 4;
            if pos + mime_len + 4 > data.len() {
                return None;
            }
            let mime_s = std::str::from_utf8(&data[pos..pos + mime_len]).unwrap_or("");
            let is_png = mime_s.to_ascii_lowercase().contains("png");
            pos += mime_len;
            let desc_len = read_be32(&data[pos..pos + 4]) as usize;
            pos += 4;
            if pos + desc_len + 20 > data.len() {
                return None;
            }
            pos += desc_len + 16;
            let img_len = read_be32(&data[pos..pos + 4]) as usize;
            pos += 4;
            if img_len == 0 || pos + img_len > data.len() {
                return None;
            }
            let img = data[pos..pos + img_len].to_vec();
            let mime = if is_png || (img.len() > 2 && img[0] == 0x89 && img[1] == 0x50) {
                "image/png"
            } else {
                "image/jpeg"
            };
            return Some((mime, img));
        }
        if is_last {
            break;
        }
        file.seek(SeekFrom::Current(block_len as i64)).ok()?;
    }
    None
}

fn extract_id3_picture(file: &mut File) -> Option<(&'static str, Vec<u8>)> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut hdr = [0u8; 10];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..3] != b"ID3" {
        return None;
    }
    let ver = hdr[3];
    let flags = hdr[5];
    let tag_size = read_syncsafe(&hdr[6..10]) as u64;
    if tag_size == 0 || tag_size > 16 * 1024 * 1024 {
        return None;
    }
    let end_pos = 10 + tag_size;
    if (flags & 0x40) != 0 {
        let mut ext = [0u8; 4];
        file.read_exact(&mut ext).ok()?;
        let ext_size = if ver == 4 {
            read_syncsafe(&ext)
        } else {
            read_be32(&ext)
        } as u64;
        let next = if ver == 4 { 10 + ext_size } else { 14 + ext_size };
        file.seek(SeekFrom::Start(next)).ok()?;
    }
    let is_v22 = ver == 2;
    let fhdr_len = if is_v22 { 6 } else { 10 };
    let mut fhdr = [0u8; 10];

    loop {
        let cur = file.stream_position().ok()?;
        if cur + (fhdr_len as u64) > end_pos {
            break;
        }
        file.read_exact(&mut fhdr[..fhdr_len]).ok()?;
        if fhdr[0] == 0 {
            break;
        }
        let is_pic = if is_v22 {
            &fhdr[0..3] == b"PIC"
        } else {
            &fhdr[0..4] == b"APIC"
        };
        let frame_size = if is_v22 {
            ((fhdr[3] as usize) << 16) | ((fhdr[4] as usize) << 8) | (fhdr[5] as usize)
        } else if ver == 4 {
            read_syncsafe(&fhdr[4..8]) as usize
        } else {
            read_be32(&fhdr[4..8]) as usize
        };
        if frame_size == 0
            || frame_size > 8 * 1024 * 1024
            || cur + (fhdr_len as u64) + (frame_size as u64) > end_pos
        {
            break;
        }
        if is_pic {
            let mut data = vec![0u8; frame_size];
            file.read_exact(&mut data).ok()?;
            let mut pos = 0usize;
            let enc = *data.get(pos)?;
            pos += 1;
            let is_png = if is_v22 {
                if pos + 3 > data.len() {
                    return None;
                }
                let p = data[pos..pos + 3].eq_ignore_ascii_case(b"PNG");
                pos += 3;
                p
            } else {
                let z = data[pos..].iter().position(|&b| b == 0)?;
                let m = std::str::from_utf8(&data[pos..pos + z]).unwrap_or("");
                let p = m.to_ascii_lowercase().contains("png");
                pos += z + 1;
                p
            };
            if pos >= data.len() {
                return None;
            }
            pos += 1; // picture type
            if enc == 1 || enc == 2 {
                while pos + 1 < data.len() {
                    if data[pos] == 0 && data[pos + 1] == 0 {
                        pos += 2;
                        break;
                    }
                    pos += 2;
                }
            } else {
                let z = data[pos..].iter().position(|&b| b == 0)?;
                pos += z + 1;
            }
            if pos + 32 > data.len() {
                return None;
            }
            let img = data[pos..].to_vec();
            let mime = if is_png || (img[0] == 0x89 && img[1] == 0x50) {
                "image/png"
            } else {
                "image/jpeg"
            };
            return Some((mime, img));
        }
        file.seek(SeekFrom::Current(frame_size as i64)).ok()?;
    }
    None
}

fn find_mp4_cover(file: &mut File, start: u64, end: u64) -> Option<(&'static str, Vec<u8>)> {
    let mut hdr = [0u8; 16];
    let mut pos = start;
    while pos + 8 <= end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        if file.read_exact(&mut hdr[..8]).is_err() {
            break;
        }
        let mut size = read_be32(&hdr[0..4]) as u64;
        let btype = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let mut hdr_len = 8u64;
        if size == 1 {
            if pos + 16 > end || file.read_exact(&mut hdr[8..16]).is_err() {
                break;
            }
            size = ((read_be32(&hdr[8..12]) as u64) << 32) | (read_be32(&hdr[12..16]) as u64);
            hdr_len = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < hdr_len || pos + size > end {
            break;
        }
        let body_start = pos + hdr_len;
        let box_end = pos + size;

        if &btype == b"moov" || &btype == b"udta" || &btype == b"ilst" {
            if let Some(found) = find_mp4_cover(file, body_start, box_end) {
                return Some(found);
            }
        } else if &btype == b"meta" && body_start + 4 < box_end {
            if let Some(found) = find_mp4_cover(file, body_start + 4, box_end) {
                return Some(found);
            }
        } else if &btype == b"covr" {
            let mut dpos = body_start;
            while dpos + 16 <= box_end {
                file.seek(SeekFrom::Start(dpos)).ok()?;
                if file.read_exact(&mut hdr[..8]).is_err() {
                    break;
                }
                let dsize = read_be32(&hdr[0..4]) as u64;
                let dtype = [hdr[4], hdr[5], hdr[6], hdr[7]];
                if dsize < 16 || dpos + dsize > box_end {
                    break;
                }
                if &dtype == b"data" {
                    let mut tbuf = [0u8; 8];
                    if file.read_exact(&mut tbuf).is_err() {
                        break;
                    }
                    let img_type = read_be32(&tbuf[0..4]) & 0xFFFFFF;
                    let img_len = (dsize - 16) as usize;
                    if img_len > 32 && img_len < 8 * 1024 * 1024 {
                        let mut img = vec![0u8; img_len];
                        if file.read_exact(&mut img).is_ok() {
                            let mime = if img_type == 14 || (img[0] == 0x89 && img[1] == 0x50) {
                                "image/png"
                            } else {
                                "image/jpeg"
                            };
                            return Some((mime, img));
                        }
                    }
                }
                dpos += dsize;
            }
        }
        pos = box_end;
    }
    None
}

fn find_fourcc_in_mp4(file: &mut File, start: u64, end: u64, target: &[u8; 4]) -> bool {
    let mut hdr = [0u8; 16];
    let mut pos = start;
    while pos + 8 <= end {
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut hdr[..8]).is_err() {
            break;
        }
        let mut size = read_be32(&hdr[0..4]) as u64;
        let btype = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let mut hdr_len = 8u64;
        if size == 1 {
            if pos + 16 > end || file.read_exact(&mut hdr[8..16]).is_err() {
                break;
            }
            size = ((read_be32(&hdr[8..12]) as u64) << 32) | (read_be32(&hdr[12..16]) as u64);
            hdr_len = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < hdr_len || pos + size > end {
            break;
        }
        if &btype == target {
            return true;
        }
        let body_start = pos + hdr_len;
        let box_end = pos + size;
        if &btype == b"moov"
            || &btype == b"trak"
            || &btype == b"mdia"
            || &btype == b"minf"
            || &btype == b"stbl"
        {
            if find_fourcc_in_mp4(file, body_start, box_end, target) {
                return true;
            }
        } else if &btype == b"stsd" && body_start + 8 < box_end {
            if find_fourcc_in_mp4(file, body_start + 8, box_end, target) {
                return true;
            }
        }
        pos = box_end;
    }
    false
}

fn is_mp4_alac(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    find_fourcc_in_mp4(&mut f, 0, len, b"alac")
}

fn ensure_transcoded_flac(state: &State, path: &Path, size: u64) -> Option<PathBuf> {
    let _guard = state.transcode_lock.lock().ok()?;
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    size.hash(&mut hasher);
    let key = format!("{:016x}", hasher.finish());
    let out_path = state.cache_dir.join(format!("{key}.flac"));

    if out_path.is_file() && fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0) > 0 {
        return Some(out_path);
    }

    fs::create_dir_all(&state.cache_dir).ok()?;
    let tmp_path = state.cache_dir.join(format!("{key}.tmp.flac"));
    let _ = fs::remove_file(&tmp_path);

    let status = Command::new("ffmpeg")
        .arg("-y")
        .arg("-v")
        .arg("error")
        .arg("-i")
        .arg(path)
        .arg("-vn")
        .arg("-c:a")
        .arg("flac")
        .arg("-compression_level")
        .arg("0")
        .arg("-f")
        .arg("flac")
        .arg(&tmp_path)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;

    if status.success() && fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0) > 0 {
        let _ = fs::remove_file(&out_path);
        fs::rename(&tmp_path, &out_path).ok()?;
        return Some(out_path);
    }
    let _ = fs::remove_file(&tmp_path);
    None
}

fn clear_cache_dir(cache_dir: &Path) {
    if cache_dir.exists() {
        let _ = fs::remove_dir_all(cache_dir);
    }
}

fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    let rest = header.trim().strip_prefix("bytes=")?;
    let part = rest.split(',').next()?.trim();
    let (start_s, end_s) = part.split_once('-')?;
    if total == 0 {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        Some((total.saturating_sub(suffix), total - 1))
    } else {
        let start: u64 = start_s.trim().parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_s.trim().is_empty() {
            total - 1
        } else {
            end_s.trim().parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

fn extract_json_path(body: &str) -> Option<String> {
    let key_pos = body.find("\"path\"")?;
    let after_key = &body[key_pos + 6..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let mut chars = after_colon[1..].chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(result),
            '\\' => match chars.next() {
                Some('"') => result.push('"'),
                Some('\\') => result.push('\\'),
                Some('/') => result.push('/'),
                Some('n') => result.push('\n'),
                Some('r') => result.push('\r'),
                Some('t') => result.push('\t'),
                Some('u') => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        if let Some(h) = chars.next() {
                            hex.push(h);
                        }
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            result.push(ch);
                        }
                    }
                }
                Some(other) => result.push(other),
                None => break,
            },
            c => result.push(c),
        }
    }
    None
}

fn send_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}

fn send_json(stream: &mut TcpStream, json: &str) {
    send_response(
        stream,
        "200 OK",
        "application/json; charset=utf-8",
        json.as_bytes(),
    );
}

fn add_and_select_folder(state: &State, folder: PathBuf) -> usize {
    let tracks = scan_folder(&folder);
    let count = tracks.len();
    if let Ok(mut lib) = state.lib.write() {
        let key = norm_path_key(&folder);
        if !lib.folders.iter().any(|f| norm_path_key(f) == key) {
            lib.folders.push(folder.clone());
        }
        lib.active = Some(folder);
        lib.tracks = tracks;
        save_cfg(&state.cfg_path, &lib.folders, lib.active.as_deref());
    }
    count
}

fn select_existing_folder(state: &State, folder: PathBuf) -> usize {
    let tracks = scan_folder(&folder);
    let count = tracks.len();
    if let Ok(mut lib) = state.lib.write() {
        lib.active = Some(folder);
        lib.tracks = tracks;
        save_cfg(&state.cfg_path, &lib.folders, lib.active.as_deref());
    }
    count
}

fn remove_folder(state: &State, target: &Path) -> usize {
    let tkey = norm_path_key(target);
    let next_active = {
        let Ok(mut lib) = state.lib.write() else {
            return 0;
        };
        lib.folders.retain(|f| norm_path_key(f) != tkey);
        let was_active = lib
            .active
            .as_ref()
            .map(|a| norm_path_key(a) == tkey)
            .unwrap_or(false);
        if was_active {
            lib.active = lib.folders.first().cloned();
            lib.active.clone()
        } else {
            save_cfg(&state.cfg_path, &lib.folders, lib.active.as_deref());
            return lib.tracks.len();
        }
    };

    let tracks = match &next_active {
        Some(f) if f.is_dir() => scan_folder(f),
        _ => Vec::new(),
    };
    let count = tracks.len();
    if let Ok(mut lib) = state.lib.write() {
        lib.tracks = tracks;
        save_cfg(&state.cfg_path, &lib.folders, lib.active.as_deref());
    }
    count
}

fn info_json(state: &State) -> String {
    let Ok(lib) = state.lib.read() else {
        return "{\"folder\":\"\",\"folders\":[],\"count\":0}".to_string();
    };
    let active_str = lib
        .active
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut folders_json = String::from("[");
    for (i, f) in lib.folders.iter().enumerate() {
        if i > 0 {
            folders_json.push(',');
        }
        folders_json.push('"');
        folders_json.push_str(&json_escape(&f.to_string_lossy()));
        folders_json.push('"');
    }
    folders_json.push(']');
    format!(
        "{{\"folder\":\"{}\",\"folders\":{folders_json},\"count\":{}}}",
        json_escape(&active_str),
        lib.tracks.len()
    )
}

fn stream_file_range(stream: &mut TcpStream, path: &Path, mime: &str, range_hdr: Option<&str>) {
    let Ok(mut file) = File::open(path) else {
        send_response(stream, "404 Not Found", "text/plain", b"open failed");
        return;
    };
    let Ok(total) = file.metadata().map(|m| m.len()) else {
        send_response(stream, "500 Internal Server Error", "text/plain", b"stat");
        return;
    };

    let (status, start, end, extra_hdr) = if let Some(rh) = range_hdr {
        if let Some((s, e)) = parse_range(rh, total) {
            (
                "206 Partial Content",
                s,
                e,
                format!("Content-Range: bytes {s}-{e}/{total}\r\n"),
            )
        } else {
            let hdr = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\n\
                 Content-Range: bytes */{total}\r\n\
                 Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(hdr.as_bytes());
            return;
        }
    } else if total == 0 {
        send_response(stream, "200 OK", mime, &[]);
        return;
    } else {
        ("200 OK", 0, total - 1, String::new())
    };

    let length = end - start + 1;
    let hdr = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {length}\r\n\
         Accept-Ranges: bytes\r\n\
         {extra_hdr}\
         Cache-Control: no-cache\r\n\
         Connection: close\r\n\r\n"
    );
    if stream.write_all(hdr.as_bytes()).is_err() {
        return;
    }
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }

    let mut buf = [0u8; STREAM_BUF_SIZE];
    let mut remaining = length;
    while remaining > 0 {
        let to_read = (remaining as usize).min(STREAM_BUF_SIZE);
        let n = match file.read(&mut buf[..to_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if stream.write_all(&buf[..n]).is_err() {
            break;
        }
        remaining -= n as u64;
    }
    let _ = stream.flush();
}

fn handle_cover(stream: &mut TcpStream, state: &State, id: &str) {
    let (path, ext) = {
        let Ok(lib) = state.lib.read() else {
            send_response(stream, "404 Not Found", "text/plain", &[]);
            return;
        };
        let Some(t) = lib.tracks.iter().find(|t| t.id == id) else {
            send_response(stream, "404 Not Found", "text/plain", &[]);
            return;
        };
        (t.path.clone(), t.ext.clone())
    };

    let mut result: Option<(&'static str, Vec<u8>)> = None;
    if matches!(ext.as_str(), "mp3" | "flac" | "m4a") {
        if let Ok(mut f) = File::open(&path) {
            result = match ext.as_str() {
                "mp3" => extract_id3_picture(&mut f),
                "flac" => extract_flac_picture(&mut f),
                "m4a" => f
                    .metadata()
                    .ok()
                    .and_then(|m| find_mp4_cover(&mut f, 0, m.len())),
                _ => None,
            };
        }
    }

    if result.is_none() {
        if let Some(dir) = path.parent() {
            for name in [
                "cover.jpg",
                "cover.jpeg",
                "cover.png",
                "folder.jpg",
                "folder.png",
                "front.jpg",
                "front.png",
            ] {
                let cand = dir.join(name);
                if let Ok(meta) = fs::metadata(&cand) {
                    if meta.is_file() && meta.len() > 0 && meta.len() <= 4 * 1024 * 1024 {
                        if let Ok(bytes) = fs::read(&cand) {
                            let mime = if name.ends_with(".png") {
                                "image/png"
                            } else {
                                "image/jpeg"
                            };
                            result = Some((mime, bytes));
                            break;
                        }
                    }
                }
            }
        }
    }

    match result {
        Some((mime, bytes)) => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: {mime}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: max-age=3600\r\n\
                 Connection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
        None => send_response(stream, "404 Not Found", "text/plain", &[]),
    }
}

fn handle_audio(stream: &mut TcpStream, state: &State, id: &str, range_hdr: Option<&str>) {
    let (path, ext, size) = {
        let Ok(lib) = state.lib.read() else {
            send_response(stream, "500 Internal Server Error", "text/plain", b"lock");
            return;
        };
        let Some(t) = lib.tracks.iter().find(|t| t.id == id) else {
            send_response(stream, "404 Not Found", "text/plain", b"not found");
            return;
        };
        (t.path.clone(), t.ext.clone(), t.size)
    };

    if ext == "wma" || (ext == "m4a" && is_mp4_alac(&path)) {
        match ensure_transcoded_flac(state, &path, size) {
            Some(cached) => stream_file_range(stream, &cached, "audio/flac", range_hdr),
            None => send_response(
                stream,
                "500 Internal Server Error",
                "text/plain",
                b"ffmpeg transcode failed",
            ),
        }
        return;
    }

    stream_file_range(stream, &path, mime_for_ext(&ext), range_hdr);
}

fn handle_client(mut stream: TcpStream, state: Arc<State>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut content_len: usize = 0;
    let mut range_hdr: Option<String> = None;

    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("range") {
                range_hdr = Some(v.trim().to_string());
            }
        }
    }

    let mut body = Vec::new();
    if content_len > 0 && content_len <= 64 * 1024 {
        body.resize(content_len, 0);
        if reader.read_exact(&mut body).is_err() {
            return;
        }
    }

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            send_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes(),
            );
        }
        ("GET", "/favicon.ico") | ("GET", "/api/default-cover") => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: image/png\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: max-age=86400\r\n\
                 Connection: close\r\n\r\n",
                DEFAULT_COVER_PNG.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(DEFAULT_COVER_PNG);
            let _ = stream.flush();
        }
        ("GET", "/api/info") => {
            let json = info_json(&state);
            send_json(&mut stream, &json);
        }
        ("GET", "/api/tracks") => {
            let json = match state.lib.read() {
                Ok(lib) => {
                    let mut out = String::with_capacity(lib.tracks.len() * 96 + 2);
                    out.push('[');
                    for (i, t) in lib.tracks.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str("{\"id\":\"");
                        out.push_str(&t.id);
                        out.push_str("\",\"name\":\"");
                        out.push_str(&json_escape(&t.name));
                        out.push_str("\",\"dir\":\"");
                        out.push_str(&json_escape(&t.dir));
                        out.push_str("\",\"ext\":\"");
                        out.push_str(&json_escape(&t.ext));
                        out.push_str("\",\"size\":");
                        out.push_str(&t.size.to_string());
                        out.push('}');
                    }
                    out.push(']');
                    out
                }
                Err(_) => "[]".to_string(),
            };
            send_json(&mut stream, &json);
        }
        ("GET", p) if p.starts_with("/api/cover/") => {
            let id = &p["/api/cover/".len()..];
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                handle_cover(&mut stream, &state, id);
            } else {
                send_response(&mut stream, "404 Not Found", "text/plain", &[]);
            }
        }
        ("GET", p) if p.starts_with("/api/audio/") => {
            let id = &p["/api/audio/".len()..];
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                handle_audio(&mut stream, &state, id, range_hdr.as_deref());
            } else {
                send_response(&mut stream, "400 Bad Request", "text/plain", b"bad id");
            }
        }
        ("POST", "/api/pick-folder") => match pick_folder_native() {
            Some(folder) => {
                let count = add_and_select_folder(&state, folder.clone());
                let json = format!(
                    "{{\"ok\":true,\"folder\":\"{}\",\"count\":{count}}}",
                    json_escape(&folder.to_string_lossy())
                );
                send_json(&mut stream, &json);
            }
            None => send_json(&mut stream, "{\"ok\":false}"),
        },
        ("POST", "/api/set-folder") => {
            let text = String::from_utf8_lossy(&body);
            let raw = extract_json_path(&text).unwrap_or_else(|| text.trim().to_string());
            let clean = raw.trim().trim_matches('"');
            let folder = PathBuf::from(clean);
            if !clean.is_empty() && folder.is_dir() {
                let count = add_and_select_folder(&state, folder.clone());
                let json = format!(
                    "{{\"ok\":true,\"folder\":\"{}\",\"count\":{count}}}",
                    json_escape(&folder.to_string_lossy())
                );
                send_json(&mut stream, &json);
            } else {
                send_json(&mut stream, "{\"ok\":false,\"error\":\"Folder not found\"}");
            }
        }
        ("POST", "/api/select-folder") => {
            let text = String::from_utf8_lossy(&body);
            let raw = extract_json_path(&text).unwrap_or_else(|| text.trim().to_string());
            let clean = raw.trim().trim_matches('"');
            let folder = PathBuf::from(clean);
            if !clean.is_empty() && folder.is_dir() {
                let count = select_existing_folder(&state, folder.clone());
                let json = format!(
                    "{{\"ok\":true,\"folder\":\"{}\",\"count\":{count}}}",
                    json_escape(&folder.to_string_lossy())
                );
                send_json(&mut stream, &json);
            } else {
                send_json(&mut stream, "{\"ok\":false,\"error\":\"Folder not found\"}");
            }
        }
        ("POST", "/api/remove-folder") => {
            let text = String::from_utf8_lossy(&body);
            let raw = extract_json_path(&text).unwrap_or_else(|| text.trim().to_string());
            let clean = raw.trim().trim_matches('"');
            let count = remove_folder(&state, Path::new(clean));
            send_json(&mut stream, &format!("{{\"ok\":true,\"count\":{count}}}"));
        }
        ("POST", "/api/rescan") => {
            let current = state.lib.read().ok().and_then(|l| l.active.clone());
            let count = match current {
                Some(folder) if folder.is_dir() => select_existing_folder(&state, folder),
                _ => 0,
            };
            send_json(&mut stream, &format!("{{\"ok\":true,\"count\":{count}}}"));
        }
        ("POST", "/api/quit") => {
            send_json(&mut stream, "{\"ok\":true}");
            state.shutdown.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", state.port));
            tray::request_close();
        }
        _ => send_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

fn main() {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let cfg_path = exe_dir.join(CFG_NAME);
    let legacy_cfg_path = exe_dir.join(LEGACY_CFG_NAME);
    let cache_dir = env::temp_dir().join("n0playCache");

    let mut no_browser = false;
    let mut custom_port: Option<u16> = None;
    let mut arg_folder: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--no-browser" {
            no_browser = true;
        } else if arg == "--port" {
            if let Some(p_str) = args.next() {
                custom_port = p_str.parse::<u16>().ok();
            }
        } else {
            let p = PathBuf::from(&arg);
            if p.is_dir() {
                arg_folder = Some(p);
            }
        }
    }

    let (mut folders, mut active) = load_cfg(&cfg_path, &legacy_cfg_path);
    if let Some(af) = arg_folder {
        let key = norm_path_key(&af);
        if !folders.iter().any(|f| norm_path_key(f) == key) {
            folders.push(af.clone());
        }
        active = Some(af);
    }

    let initial_tracks = match &active {
        Some(f) => {
            save_cfg(&cfg_path, &folders, active.as_deref());
            scan_folder(f)
        }
        None => Vec::new(),
    };

    let desired_port = custom_port.unwrap_or(DEFAULT_PORT);
    let listener = TcpListener::bind(("127.0.0.1", desired_port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .expect("Failed to bind local port");
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}");

    let state = Arc::new(State {
        lib: RwLock::new(Library {
            folders,
            active,
            tracks: initial_tracks,
        }),
        cfg_path,
        cache_dir: cache_dir.clone(),
        transcode_lock: Mutex::new(()),
        shutdown: AtomicBool::new(false),
        port,
        url: url.clone(),
    });

    if !no_browser {
        open_browser(&url);
    }

    let srv_state = Arc::clone(&state);
    let server_thread = thread::spawn(move || {
        for conn in listener.incoming() {
            if srv_state.shutdown.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(stream) = conn {
                let st = Arc::clone(&srv_state);
                thread::spawn(move || handle_client(stream, st));
            }
        }
    });

    if no_browser {
        let _ = server_thread.join();
    } else {
        tray::run_tray_loop(Arc::clone(&state));
        state.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", port));
        let _ = server_thread.join();
    }

    clear_cache_dir(&cache_dir);
}
