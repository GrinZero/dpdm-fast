use parking_lot::{Condvar, Mutex};
use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Upstream `cli-spinners` `dots` frames (ora default, 80ms interval).
const UNICODE_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const UNICODE_INTERVAL_MS: u64 = 80;

/// ASCII fallback frames for non-Unicode terminals (matches `ora` / `cli-spinners` `line`).
const ASCII_FRAMES: &[&str] = &["-", "\\", "|", "/"];
const ASCII_INTERVAL_MS: u64 = 130;

/// DEC Private Mode 2026: Synchronized Output (matches `ora` v9, eliminates terminal flicker).
const SYNC_OUTPUT_START: &str = "\x1b[?2026h";
const SYNC_OUTPUT_END: &str = "\x1b[?2026l";
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const CLEAR_LINE: &str = "\r\x1b[2K";
const PANIC_RESTORE_SEQ: &[u8] = b"\r\x1b[2K\x1b[?25h\x1b[?2026l";

static HIDDEN_CURSOR_COUNT: AtomicUsize = AtomicUsize::new(0);
static PANIC_HOOK_INSTALLED: Once = Once::new();

fn restore_cursor_if_hidden_on_panic() {
    if HIDDEN_CURSOR_COUNT.swap(0, Ordering::AcqRel) > 0 {
        let mut stderr = io::stderr();
        let _ = stderr.write_all(PANIC_RESTORE_SEQ);
        let _ = stderr.flush();
    }
}

fn install_cursor_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_cursor_if_hidden_on_panic();
            prev_hook(info);
        }));
    });
}

fn acquire_hidden_cursor_guard() {
    HIDDEN_CURSOR_COUNT.fetch_add(1, Ordering::AcqRel);
    install_cursor_panic_hook();
}

fn release_hidden_cursor_guard() {
    let mut cur = HIDDEN_CURSOR_COUNT.load(Ordering::Acquire);
    while cur > 0 {
        match HIDDEN_CURSOR_COUNT.compare_exchange_weak(
            cur,
            cur - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

#[cfg(unix)]
static SIGINT_GUARD_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn sigint_restore_cursor(_sig: libc::c_int) {
    // Strictly POSIX async-signal-safe: write static bytes to STDERR_FILENO, restore SIG_DFL, re-raise.
    const RESTORE_SEQ: &[u8] = b"\r\x1b[2K\x1b[?25h\x1b[?2026l";
    unsafe {
        let _ = libc::write(
            libc::STDERR_FILENO,
            RESTORE_SEQ.as_ptr() as *const libc::c_void,
            RESTORE_SEQ.len(),
        );
        libc::signal(libc::SIGINT, libc::SIG_DFL);
        libc::raise(libc::SIGINT);
    }
}

#[cfg(unix)]
fn install_sigint_guard() -> bool {
    if SIGINT_GUARD_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    unsafe {
        let prev = libc::signal(
            libc::SIGINT,
            sigint_restore_cursor as *const () as libc::sighandler_t,
        );
        if prev != libc::SIG_DFL {
            // Respect any non-default handler already installed by host process.
            libc::signal(libc::SIGINT, prev);
            SIGINT_GUARD_ACTIVE.store(false, Ordering::Release);
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn uninstall_sigint_guard(installed: bool) {
    if installed {
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        SIGINT_GUARD_ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(not(unix))]
fn install_sigint_guard() -> bool {
    false
}

#[cfg(not(unix))]
fn uninstall_sigint_guard(_installed: bool) {}

/// Detect whether stdout & stderr are interactive terminals and not running in CI
/// (aligned with upstream `dpdm`: `process.stdout.isTTY && !process.env.CI` + `ora` `stderr.isTTY`).
pub fn default_progress_enabled() -> bool {
    if is_ci_env() || is_dumb_term() {
        return false;
    }
    io::stdout().is_terminal() && io::stderr().is_terminal()
}

fn is_ci_env() -> bool {
    match env::var("CI") {
        Ok(val) => !val.is_empty() && val != "0" && !val.eq_ignore_ascii_case("false"),
        Err(_) => false,
    }
}

fn is_dumb_term() -> bool {
    env::var("TERM")
        .map(|t| t.eq_ignore_ascii_case("dumb"))
        .unwrap_or(false)
}

fn supports_color_stderr() -> bool {
    if env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if let Ok(force) = env::var("CLICOLOR_FORCE") {
        if force != "0" && !force.is_empty() {
            return true;
        }
    }
    if let Ok(force) = env::var("FORCE_COLOR") {
        if force != "0" && !force.is_empty() {
            return true;
        }
    }
    !is_dumb_term() && io::stderr().is_terminal()
}

fn supports_unicode() -> bool {
    #[cfg(not(windows))]
    {
        // Aligned with upstream `is-unicode-supported` (used by `ora` / `log-symbols`):
        // Unix supports UTF-8 unless running in raw Linux kernel console (`TERM=linux`)
        // or explicitly forced into ASCII POSIX/C locale.
        if env::var("TERM")
            .map(|t| t.eq_ignore_ascii_case("linux"))
            .unwrap_or(false)
        {
            return false;
        }
        if let Ok(lang) = env::var("LC_ALL")
            .or_else(|_| env::var("LC_CTYPE"))
            .or_else(|_| env::var("LANG"))
        {
            let upper = lang.to_ascii_uppercase();
            if upper == "C" || upper == "POSIX" {
                return false;
            }
        }
        true
    }
    #[cfg(windows)]
    {
        env::var_os("WT_SESSION").is_some()
            || env::var_os("TERMINUS_SUBLIME").is_some()
            || env::var("TERM_PROGRAM")
                .map(|v| v == "vscode" || v == "Hyper")
                .unwrap_or(false)
            || env::var("TERM")
                .map(|v| v == "xterm-256color" || v == "alacritty")
                .unwrap_or(false)
            || env::var("ConEmuTask").map(|v| v == "{cmd::Cmder}").unwrap_or(false)
    }
}

fn stderr_terminal_width() -> usize {
    #[cfg(unix)]
    {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    if let Ok(cols) = env::var("COLUMNS") {
        if let Ok(parsed) = cols.parse::<usize>() {
            if parsed > 0 {
                return parsed;
            }
        }
    }
    80
}

/// Approximate terminal column width of a Unicode scalar (handles ASCII, combining marks,
/// CJK/Hangul/Fullwidth characters, and common emoji without external crates).
#[inline]
fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || (0x7f..0xa0).contains(&cp) {
        return 0;
    }
    if cp < 0x300 {
        return 1;
    }
    // Combining diacritical marks
    if (0x0300..=0x036F).contains(&cp)
        || (0x1AB0..=0x1AFF).contains(&cp)
        || (0x1DC0..=0x1DFF).contains(&cp)
        || (0x20D0..=0x20FF).contains(&cp)
        || (0xFE20..=0xFE2F).contains(&cp)
    {
        return 0;
    }
    // East Asian Wide / Fullwidth + common emoji blocks
    if (0x1100..=0x115F).contains(&cp)
        || cp == 0x2329
        || cp == 0x232A
        || (0x2E80..=0x303E).contains(&cp)
        || (0x3040..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE19).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x3FFFD).contains(&cp)
    {
        return 2;
    }
    1
}

#[inline]
pub fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn truncate_end_by_cols(s: &str, max_cols: usize, unicode: bool) -> String {
    if str_display_width(s) <= max_cols {
        return s.to_string();
    }
    let ellipsis = if unicode { "…" } else { "..." };
    let ellipsis_w = str_display_width(ellipsis);
    if max_cols <= ellipsis_w {
        let mut out = String::new();
        let mut w = 0;
        for ch in s.chars() {
            let cw = char_display_width(ch);
            if w + cw > max_cols {
                break;
            }
            out.push(ch);
            w += cw;
        }
        return out;
    }
    let budget = max_cols - ellipsis_w;
    let mut out = String::with_capacity(s.len().min(max_cols + 4));
    let mut w = 0;
    for ch in s.chars() {
        let cw = char_display_width(ch);
        if w + cw > budget {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push_str(ellipsis);
    out
}

/// Truncate a relative file path cleanly in the middle by terminal display columns
/// so the spinner line never wraps and leaves ghost lines on narrow terminals.
pub fn truncate_path_middle(path: &str, max_cols: usize, unicode: bool) -> String {
    if str_display_width(path) <= max_cols {
        return path.to_string();
    }
    let ellipsis = if unicode { "…" } else { "..." };
    let ellipsis_w = str_display_width(ellipsis);
    if max_cols <= ellipsis_w + 2 {
        return truncate_end_by_cols(path, max_cols, unicode);
    }
    let avail = max_cols - ellipsis_w;
    // Favor keeping the filename tail readable (approx 1/3 head, 2/3 tail)
    let head_budget = avail / 3;
    let tail_budget = avail - head_budget;

    let mut head = String::new();
    let mut head_w = 0usize;
    for ch in path.chars() {
        let cw = char_display_width(ch);
        if head_w + cw > head_budget {
            break;
        }
        head.push(ch);
        head_w += cw;
    }

    let mut tail_rev: Vec<char> = Vec::new();
    let mut tail_w = 0usize;
    for ch in path.chars().rev() {
        let cw = char_display_width(ch);
        if tail_w + cw > tail_budget {
            break;
        }
        tail_rev.push(ch);
        tail_w += cw;
    }

    let mut out = String::with_capacity(head.len() + ellipsis.len() + tail_rev.len() * 2);
    out.push_str(&head);
    out.push_str(ellipsis);
    for ch in tail_rev.into_iter().rev() {
        out.push(ch);
    }
    out
}

/// Format the live spinner line text matching upstream `dpdm`:
/// `[ended/total] Analyzing <relative_path>...`
pub fn format_analyzing_line(
    ended: usize,
    total: usize,
    current: &str,
    max_width: usize,
    unicode: bool,
) -> String {
    // Reserve 2 columns for `<frame> ` and 1 safety column to avoid auto-wrap at last column
    let text_budget = max_width.saturating_sub(3);
    if total == 0 && current.is_empty() {
        let msg = "Start analyzing dependencies...";
        return if text_budget > 0 && str_display_width(msg) > text_budget {
            truncate_end_by_cols(msg, text_budget, unicode)
        } else {
            msg.to_string()
        };
    }
    if current.is_empty() {
        let msg = format!("[{}/{}] Analyzing...", ended, total);
        return if text_budget > 0 && str_display_width(&msg) > text_budget {
            truncate_end_by_cols(&msg, text_budget, unicode)
        } else {
            msg
        };
    }
    let prefix = format!("[{}/{}] Analyzing ", ended, total);
    let suffix = "...";
    let fixed_w = str_display_width(&prefix) + str_display_width(suffix);
    if text_budget > fixed_w + 4 {
        let path_budget = text_budget - fixed_w;
        let display_path = truncate_path_middle(current, path_budget, unicode);
        format!("{}{}{}", prefix, display_path, suffix)
    } else if text_budget > 0 {
        let full = format!("{}{}{}", prefix, current, suffix);
        truncate_end_by_cols(&full, text_budget, unicode)
    } else {
        format!("{}{}{}", prefix, current, suffix)
    }
}

struct ProgressState {
    total: AtomicUsize,
    ended: AtomicUsize,
    animated: bool,
    unicode: bool,
    color: bool,
    cursor_hidden: AtomicBool,
    sigint_installed: AtomicBool,
    /// Updated opportunistically via `try_lock()` so worker threads NEVER block on UI state.
    current: Mutex<String>,
    stop_lock: Mutex<bool>,
    stop_cv: Condvar,
    finished: AtomicBool,
}

impl ProgressState {
    fn render_frame(&self, frame: &str, out_buf: &mut String) {
        let ended = self.ended.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let cur_snapshot = self.current.lock().clone();
        let width = stderr_terminal_width();
        let text = format_analyzing_line(ended, total, &cur_snapshot, width, self.unicode);

        out_buf.clear();
        out_buf.push_str(SYNC_OUTPUT_START);
        out_buf.push_str(CLEAR_LINE);
        if self.color {
            // Cyan spinner frame matching upstream `ora` default color: 'cyan'
            out_buf.push_str("\x1b[36m");
            out_buf.push_str(frame);
            out_buf.push_str("\x1b[0m ");
        } else {
            out_buf.push_str(frame);
            out_buf.push(' ');
        }
        out_buf.push_str(&text);
        out_buf.push_str(SYNC_OUTPUT_END);

        let mut stderr = io::stderr().lock();
        let _ = stderr.write_all(out_buf.as_bytes());
        let _ = stderr.flush();
    }
}

/// Flagship lock-free progress reporter aligned with upstream `dpdm` (`ora`).
///
/// - Hot path (`on_start` / `on_end`): two `AtomicUsize::fetch_add(Relaxed)` ops (~2ns) plus a
///   non-blocking `try_lock()` string copy only when animated rendering is active.
/// - Rendering runs on a dedicated background thread (spawned ONLY when interactive animation is
///   enabled), using DEC synchronized output (`\x1b[?2026h`/`l`), cursor hide/show RAII safety,
///   and instant `Condvar` teardown with zero sleep lag.
#[derive(Clone)]
pub struct Progress {
    state: Arc<ProgressState>,
    handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("ended", &self.state.ended.load(Ordering::Relaxed))
            .field("total", &self.state.total.load(Ordering::Relaxed))
            .field("animated", &self.state.animated)
            .finish()
    }
}

impl Progress {
    /// Start a progress reporter.
    ///
    /// When `show_progress` is true AND stderr is an interactive terminal (not dumb), spawns a
    /// flicker-free `ora`-compatible spinner thread on stderr. Otherwise runs completely silent
    /// during traversal (zero threads, zero allocations) while still maintaining exact atomic
    /// `(ended, total)` counters for the completion line.
    pub fn start(show_progress: bool) -> Self {
        let stderr_is_tty = io::stderr().is_terminal() && !is_dumb_term();
        let animated = show_progress && stderr_is_tty;
        let unicode = supports_unicode();
        let color = supports_color_stderr();

        let state = Arc::new(ProgressState {
            total: AtomicUsize::new(0),
            ended: AtomicUsize::new(0),
            animated,
            unicode,
            color,
            cursor_hidden: AtomicBool::new(false),
            sigint_installed: AtomicBool::new(false),
            current: Mutex::new(String::with_capacity(128)),
            stop_lock: Mutex::new(false),
            stop_cv: Condvar::new(),
            finished: AtomicBool::new(false),
        });

        let handle = if animated {
            let frames = if unicode {
                UNICODE_FRAMES
            } else {
                ASCII_FRAMES
            };
            let frame_ticks: usize = 2; // Advance spinner glyph every 2 ticks -> exact 80ms Unicode / 130ms ASCII cadence
            let tick_interval = Duration::from_millis(if unicode {
                UNICODE_INTERVAL_MS / frame_ticks as u64
            } else {
                ASCII_INTERVAL_MS / frame_ticks as u64
            });
            let bg_state = Arc::clone(&state);

            // Install SIGINT cursor-restore guard & hide cursor before initial frame
            if install_sigint_guard() {
                state.sigint_installed.store(true, Ordering::Release);
            }
            {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(HIDE_CURSOR.as_bytes());
                let _ = stderr.flush();
                state.cursor_hidden.store(true, Ordering::Release);
                acquire_hidden_cursor_guard();
            }

            let join = thread::Builder::new()
                .name("dpdm-progress".to_string())
                .spawn(move || {
                    let mut out_buf = String::with_capacity(256);
                    let mut tick = 0usize;
                    let mut last_frame_idx = usize::MAX;
                    let mut last_counts = (usize::MAX, usize::MAX);
                    loop {
                        let frame_idx = (tick / frame_ticks) % frames.len();
                        let counts = (
                            bg_state.ended.load(Ordering::Relaxed),
                            bg_state.total.load(Ordering::Relaxed),
                        );
                        if frame_idx != last_frame_idx || counts != last_counts {
                            bg_state.render_frame(frames[frame_idx], &mut out_buf);
                            last_frame_idx = frame_idx;
                            last_counts = counts;
                        }
                        tick = tick.wrapping_add(1);

                        let mut stopped = bg_state.stop_lock.lock();
                        if *stopped {
                            break;
                        }
                        let _ = bg_state.stop_cv.wait_for(&mut stopped, tick_interval);
                        if *stopped {
                            break;
                        }
                    }
                })
                .ok();
            join
        } else {
            None
        };

        Self {
            state,
            handle: Arc::new(Mutex::new(handle)),
        }
    }

    /// Record the start of analyzing a file (`short_path` is relative to `context`).
    /// Never blocks worker threads.
    #[inline]
    pub fn on_start(&self, short_path: &str) {
        self.state.total.fetch_add(1, Ordering::Relaxed);
        if self.state.animated {
            if let Some(mut cur) = self.state.current.try_lock() {
                cur.clear();
                cur.push_str(short_path);
            }
        }
    }

    /// Record completion of analyzing a file.
    #[inline]
    pub fn on_end(&self) {
        self.state.ended.fetch_add(1, Ordering::Relaxed);
    }

    /// Return `(ended, total)` counts.
    #[inline]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.state.ended.load(Ordering::Relaxed),
            self.state.total.load(Ordering::Relaxed),
        )
    }

    fn stop_render_thread(&self) {
        {
            let mut stopped = self.state.stop_lock.lock();
            if !*stopped {
                *stopped = true;
                self.state.stop_cv.notify_all();
            }
        }
        if let Some(handle) = self.handle.lock().take() {
            let _ = handle.join();
        }
    }

    /// Stop the spinner and clear the active line (restoring cursor), without printing a final symbol.
    pub fn stop(&self) {
        if self.state.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop_render_thread();
        let was_hidden = self.state.cursor_hidden.swap(false, Ordering::AcqRel);
        if self.state.animated || was_hidden {
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(
                format!(
                    "{}{}{}{}",
                    SYNC_OUTPUT_START, CLEAR_LINE, SHOW_CURSOR, SYNC_OUTPUT_END
                )
                .as_bytes(),
            );
            let _ = stderr.flush();
        }
        if was_hidden {
            release_hidden_cursor_guard();
        }
        uninstall_sigint_guard(self.state.sigint_installed.swap(false, Ordering::AcqRel));
    }

    fn finish_with_symbol(&self, unicode_sym: &str, ascii_sym: &str, ansi_color: &str, text: &str) {
        if self.state.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop_render_thread();

        let sym = if self.state.unicode {
            unicode_sym
        } else {
            ascii_sym
        };
        let was_hidden = self.state.cursor_hidden.swap(false, Ordering::AcqRel);
        let mut line = String::with_capacity(text.len() + 64);
        if self.state.animated {
            line.push_str(SYNC_OUTPUT_START);
            line.push_str(CLEAR_LINE);
        }
        if self.state.color {
            line.push_str(ansi_color);
            line.push_str(sym);
            line.push_str("\x1b[0m ");
        } else {
            line.push_str(sym);
            line.push(' ');
        }
        line.push_str(text);
        line.push('\n');
        if was_hidden {
            line.push_str(SHOW_CURSOR);
        }
        if self.state.animated {
            line.push_str(SYNC_OUTPUT_END);
        }

        let mut stderr = io::stderr().lock();
        let _ = stderr.write_all(line.as_bytes());
        let _ = stderr.flush();
        if was_hidden {
            release_hidden_cursor_guard();
        }
        uninstall_sigint_guard(self.state.sigint_installed.swap(false, Ordering::AcqRel));
    }

    /// Finish with upstream `ora` succeed symbol: `✔ [ended/total] Analyze done!` on stderr.
    pub fn succeed(&self, text: &str) {
        self.finish_with_symbol("✔", "√", "\x1b[32m", text);
    }

    /// Finish with upstream `ora` fail symbol: `✖ <text>` on stderr.
    pub fn fail(&self, text: &str) {
        self.finish_with_symbol("✖", "×", "\x1b[31m", text);
    }

    /// Convenience helper matching upstream `dpdm`: `✔ [ended/total] Analyze done!`.
    pub fn succeed_analyze_done(&self) {
        let (ended, total) = self.counts();
        self.succeed(&format!("[{}/{}] Analyze done!", ended, total));
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        // Only the last Progress handle tears down & restores cursor if caller exited/panicked early
        if Arc::strong_count(&self.handle) == 1 && !self.state.finished.load(Ordering::Acquire) {
            self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_paths_in_middle_cleanly() {
        assert_eq!(truncate_path_middle("src/index.ts", 40, true), "src/index.ts");
        let long = "packages/very-deep-workspace/src/components/Dashboard/HeaderPanel.tsx";
        let t = truncate_path_middle(long, 30, true);
        assert_eq!(t.chars().count(), 30);
        assert!(t.contains('…'));
        assert!(t.ends_with("HeaderPanel.tsx"));

        let t_ascii = truncate_path_middle(long, 30, false);
        assert_eq!(str_display_width(&t_ascii), 30);
        assert!(t_ascii.contains("..."));

        // CJK wide-character path stays strictly within display column budget
        let cjk = "packages/前端核心模块/src/页面/数据分析看板总览.tsx";
        let t_cjk = truncate_path_middle(cjk, 26, true);
        assert!(str_display_width(&t_cjk) <= 26);
        assert!(t_cjk.contains('…'));
        assert!(t_cjk.ends_with(".tsx"));
    }

    #[test]
    fn formats_analyzing_line_matching_upstream() {
        assert_eq!(
            format_analyzing_line(0, 0, "", 80, true),
            "Start analyzing dependencies..."
        );
        assert_eq!(
            format_analyzing_line(3, 10, "", 80, true),
            "[3/10] Analyzing..."
        );
        assert_eq!(
            format_analyzing_line(12, 50, "src/index.ts", 80, true),
            "[12/50] Analyzing src/index.ts..."
        );
        let narrow = format_analyzing_line(
            120,
            1753,
            "packages/pkg-0/src/deep/nested/ComponentHeader.tsx",
            50,
            true,
        );
        assert!(narrow.starts_with("[120/1753] Analyzing "));
        assert!(narrow.ends_with("..."));
        assert!(str_display_width(&narrow) <= 47);

        // Ultra-narrow terminal (e.g. 22 cols) never overflows line width
        let ultra = format_analyzing_line(
            1200,
            1753,
            "packages/pkg-0/src/deep/nested/ComponentHeader.tsx",
            22,
            true,
        );
        assert!(str_display_width(&ultra) <= 19);
    }

    #[test]
    fn atomic_counters_track_start_and_end_without_blocking() {
        let p = Progress::start(false);
        assert_eq!(p.counts(), (0, 0));
        p.on_start("src/a.ts");
        p.on_start("src/b.ts");
        assert_eq!(p.counts(), (0, 2));
        p.on_end();
        assert_eq!(p.counts(), (1, 2));
        p.on_end();
        assert_eq!(p.counts(), (2, 2));
        p.stop();
    }

    #[test]
    fn fail_restores_hidden_cursor_guard_and_clears_state() {
        let p = Progress::start(false);
        p.state.cursor_hidden.store(true, Ordering::Release);
        acquire_hidden_cursor_guard();
        assert!(HIDDEN_CURSOR_COUNT.load(Ordering::Acquire) >= 1);

        p.fail("specified tsconfig \"missing.json\" is not a file");
        assert!(!p.state.cursor_hidden.load(Ordering::Acquire));
        assert!(p.state.finished.load(Ordering::Acquire));
        assert_eq!(HIDDEN_CURSOR_COUNT.load(Ordering::Acquire), 0);
    }

    #[test]
    fn panic_hook_restore_clears_hidden_cursor_guard() {
        acquire_hidden_cursor_guard();
        assert!(HIDDEN_CURSOR_COUNT.load(Ordering::Acquire) >= 1);
        restore_cursor_if_hidden_on_panic();
        assert_eq!(HIDDEN_CURSOR_COUNT.load(Ordering::Acquire), 0);
    }
}
