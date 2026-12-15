//! Pictures of a Studio viewport, taken from its window. The window may be behind others, but not
//! minimised.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Four bytes a pixel: blue, green, red, nothing.
    pub pixels: Vec<u8>,
}

/// Sizes are pixels, whatever the display scale.
pub fn prepare() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> i32 {
    unsafe { (*(list as *mut Vec<HWND>)).push(window) };
    1
}

fn title(window: HWND) -> String {
    let mut text = [0u16; 512];
    let n = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..n as usize])
}

fn size(window: HWND) -> (usize, usize) {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(window, &mut r) };
    (r.right as usize, r.bottom as usize)
}

/// The viewport of this size in the only Studio window with this place open.
pub fn viewport(place: &str, wanted: (usize, usize)) -> Option<isize> {
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut windows as *mut _ as LPARAM) };
    // An edited place has a star in its title.
    let shows = |w: &HWND| {
        let title = title(*w);
        title.strip_suffix(" - Roblox Studio").is_some_and(|t| t.trim_matches(['*', ' ']) == place)
    };
    let mut found = windows.into_iter().filter(shows);
    let (studio, None) = (found.next()?, found.next()) else { return None };
    if unsafe { IsIconic(studio) } != 0 {
        return None;
    }
    let mut parts: Vec<HWND> = Vec::new();
    unsafe { EnumChildWindows(studio, Some(collect), &mut parts as *mut _ as LPARAM) };
    // Parents come first, so the last one is the innermost.
    parts.into_iter().rfind(|w| unsafe { IsWindowVisible(*w) } != 0 && size(*w) == wanted).map(|w| w as isize)
}

pub fn grab(window: isize) -> Option<Picture> {
    let window = window as HWND;
    let (width, height) = size(window);
    if width == 0 || height == 0 {
        return None;
    }
    unsafe {
        let from = GetDC(window);
        let to = CreateCompatibleDC(null_mut());
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width as i32;
        info.bmiHeader.biHeight = -(height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(to, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut picture = None;
        if !bitmap.is_null() && !bits.is_null() {
            let old = SelectObject(to, bitmap);
            if BitBlt(to, 0, 0, width as i32, height as i32, from, 0, 0, SRCCOPY) != 0 {
                GdiFlush();
                let pixels = std::slice::from_raw_parts(bits as *const u8, width * height * 4).to_vec();
                picture = Some(Picture { width, height, pixels });
            }
            SelectObject(to, old);
            DeleteObject(bitmap);
        }
        DeleteDC(to);
        ReleaseDC(window, from);
        picture
    }
}

impl Picture {
    /// Whether it is all one colour, as windows are that cannot be read.
    pub fn blank(&self) -> bool {
        self.pixels.chunks_exact(4).all(|p| p[..3] == self.pixels[..3])
    }

    /// Whether the two are the same but for one pixel in a thousand.
    pub fn same(&self, other: &Picture) -> bool {
        if self.pixels.len() != other.pixels.len() {
            return false;
        }
        let differ = |(a, b): (&[u8], &[u8])| (0..3).any(|k| a[k].abs_diff(b[k]) > 2);
        let count = self.pixels.chunks_exact(4).zip(other.pixels.chunks_exact(4)).filter(|p| differ(*p)).count();
        count * 1000 <= self.width * self.height
    }

    pub fn jpeg(&self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 90)
            .encode(&self.pixels, self.width as u16, self.height as u16, jpeg_encoder::ColorType::Bgra)
            .ok()?;
        Some(out)
    }
}

/// Held by whoever takes pictures of one Studio, whichever process that is.
pub struct Turn(windows_sys::Win32::Foundation::HANDLE);

impl Turn {
    pub fn wait(studio: &str, limit: std::time::Duration) -> Option<Turn> {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        // The older name, so that older copies still take turns with this one.
        let name: Vec<u16> = format!("Local\\studio-mcp-{studio}\0").encode_utf16().collect();
        unsafe {
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            match WaitForSingleObject(handle, limit.as_millis() as u32) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Turn(handle)),
                _ => {
                    CloseHandle(handle);
                    None
                }
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Studio's main windows: (window, process id, title).
pub fn studios() -> Vec<(isize, u32, String)> {
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut windows as *mut _ as LPARAM) };
    windows
        .into_iter()
        .filter(|w| unsafe { IsWindowVisible(*w) } != 0)
        .filter_map(|w| {
            let title = title(w);
            if title != "Roblox Studio" && !title.ends_with(" - Roblox Studio") {
                return None;
            }
            let mut process = 0u32;
            unsafe { GetWindowThreadProcessId(w, &mut process) };
            Some((w as isize, process, title))
        })
        .collect()
}

/// Asks a window to close, as its close button does: Studio asks the user about unsaved changes.
pub fn close(window: isize) {
    unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
}

/// Whether the process is still running.
pub fn running(process: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

/// Where Studio is installed: the program the `roblox-studio:` links open.
pub fn studio_program() -> Option<std::path::PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let key: Vec<u16> = "Software\\Classes\\roblox-studio\\shell\\open\\command\0".encode_utf16().collect();
    let mut text = vec![0u16; 1024];
    let mut size = (text.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), null(), RRF_RT_REG_SZ, null_mut(), text.as_mut_ptr().cast(), &mut size)
    };
    if status != 0 {
        return None;
    }
    let command = String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1)]);
    let program = command.strip_prefix('"')?.split('"').next()?;
    Some(program.into()).filter(|p: &std::path::PathBuf| p.exists())
}

/// The title of a popup the window's process shows while the window waits on it (a save prompt,
/// a notice), if there is one.
pub fn popup(window: isize) -> Option<String> {
    let main = window as HWND;
    if unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(main) } != 0 {
        return None;
    }
    let mut owner = 0u32;
    unsafe { GetWindowThreadProcessId(main, &mut owner) };
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut windows as *mut _ as LPARAM) };
    let title = windows
        .into_iter()
        .filter(|w| *w != main && unsafe { IsWindowVisible(*w) } != 0)
        .find(|w| {
            let mut process = 0u32;
            unsafe { GetWindowThreadProcessId(*w, &mut process) };
            process == owner && !title(*w).is_empty()
        })
        .map(title);
    Some(title.unwrap_or_else(|| "a popup".into()))
}
