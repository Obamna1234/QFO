//! When the window's web content process stops (it ran out of memory or
//! crashed), the window would stay frozen on its last picture while a
//! transfer goes on unseen and cannot be cancelled (finding C1-M3). QFO
//! notices and reloads the interface, which then asks the backend for the
//! queue and the running transfer again (`transfer_snapshot`).
//!
//! - Linux: WebKitGTK's `web-process-terminated` signal.
//! - Windows: WebView2's `ProcessFailed` event (render process exited or
//!   unresponsive; if the browser process itself is gone, the webview
//!   cannot be reloaded, and that is logged).
//! - macOS: WKWebView's `webViewWebContentProcessDidTerminate`, through
//!   Tauri's `on_web_content_process_terminate` hook (see `main.rs`).
//!
//! A content process that keeps stopping is not reloaded forever: at most
//! [`MAX_RELOADS`] times within [`RELOAD_WINDOW`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Reloads allowed within [`RELOAD_WINDOW`].
pub const MAX_RELOADS: usize = 3;
/// See [`MAX_RELOADS`].
pub const RELOAD_WINDOW: Duration = Duration::from_secs(60);

/// Decides whether one more reload is allowed (the last ones are recorded).
#[derive(Debug, Default)]
pub struct Reloads(Vec<Instant>);

impl Reloads {
    /// Whether to reload at `now`; recorded if so.
    pub fn allow(&mut self, now: Instant) -> bool {
        self.0
            .retain(|t| now.saturating_duration_since(*t) < RELOAD_WINDOW);
        if self.0.len() >= MAX_RELOADS {
            return false;
        }
        self.0.push(now);
        true
    }
}

/// What happened to the web content process, in QFO's words. (Not every
/// platform reports every reason.)
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    OutOfMemory,
    Crashed,
    Unresponsive,
    Other,
}

impl Stopped {
    fn words(self) -> &'static str {
        match self {
            Stopped::OutOfMemory => "ran out of memory",
            Stopped::Crashed => "crashed",
            Stopped::Unresponsive => "stopped responding",
            Stopped::Other => "stopped",
        }
    }
}

/// Logs the stop and says whether to reload now.
pub fn on_stopped(log: &qfo_log::Log, reloads: &Mutex<Reloads>, why: Stopped) -> bool {
    let reload = reloads
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .allow(Instant::now());
    let entry = qfo_log::Entry::warning()
        .t("The window's content ")
        .t(why.words());
    log.record(if reload {
        entry.t("; it was reloaded (a running transfer goes on)")
    } else {
        entry
            .t("; it stopped again soon after reloading, so it was left as it is")
            .fix("Close QFO and open it again. A running transfer resumes where it stopped.")
    });
    reload
}

/// Watches the main window's web content process (Linux and Windows; on
/// macOS see `main.rs`).
#[allow(unused_variables)]
pub fn watch<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>, log: Arc<qfo_log::Log>) {
    let reloads = Arc::new(Mutex::new(Reloads::default()));
    #[cfg(target_os = "linux")]
    let _ = window.with_webview(move |pw| {
        use webkit2gtk::{
            HardwareAccelerationPolicy, SettingsExt, WebProcessTerminationReason as R, WebViewExt,
        };
        // QFO's interface is plain text and lists, which WebKitGTK draws
        // well without accelerated compositing. Compositing roughly doubled
        // the web process's memory (about 357 MB against 176 MB with 10,000
        // tracks, measured without a GPU), which made it the first thing to
        // run out of memory (finding C1-M3).
        if let Some(settings) = WebViewExt::settings(&pw.inner()) {
            settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        }
        pw.inner()
            .connect_web_process_terminated(move |view, reason| {
                let why = match reason {
                    R::ExceededMemoryLimit => Stopped::OutOfMemory,
                    R::Crashed => Stopped::Crashed,
                    _ => Stopped::Other,
                };
                if on_stopped(&log, &reloads, why) {
                    view.reload();
                }
            });
    });
    #[cfg(windows)]
    let _ = window.with_webview(move |pw| {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        use webview2_com::ProcessFailedEventHandler;
        let handler = ProcessFailedEventHandler::create(Box::new(move |sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            // SAFETY: `args` is a live COM object WebView2 passed to this
            // handler; `kind` is a valid place for the result.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { args.ProcessFailedKind(&mut kind)? };
            let why = if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                Stopped::Crashed
            } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
                Stopped::Unresponsive
            } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                // The webview itself is gone: nothing to reload.
                log.record(
                    qfo_log::Entry::error()
                        .t("The window's web browser component stopped")
                        .fix("Close QFO and open it again. A running transfer resumes where it stopped."),
                );
                return Ok(());
            } else {
                // A helper process (GPU, utility): WebView2 recovers by itself.
                return Ok(());
            };
            if on_stopped(&log, &reloads, why) {
                if let Some(webview) = sender {
                    // SAFETY: `webview` is the live ICoreWebView2 that sent
                    // this event, called on its own (UI) thread.
                    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                    unsafe { webview.Reload()? };
                }
            }
            Ok(())
        }));
        let mut token = 0i64;
        // SAFETY: the controller and its webview are live COM objects owned
        // by the window; WebView2 keeps its own reference to the handler.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let _ = unsafe {
            pw.controller()
                .CoreWebView2()
                .and_then(|w| w.add_ProcessFailed(&handler, &mut token))
        };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_keeps_stopping_is_not_reloaded_forever() {
        let mut r = Reloads::default();
        let t0 = Instant::now();
        for i in 0..MAX_RELOADS {
            assert!(r.allow(t0 + Duration::from_secs(i as u64)), "reload {i}");
        }
        assert!(!r.allow(t0 + Duration::from_secs(10)));
        // Once the window has passed, reloading is allowed again.
        assert!(r.allow(t0 + RELOAD_WINDOW + Duration::from_secs(5)));
    }

    #[test]
    fn stops_are_logged_in_plain_words() {
        let log = qfo_log::Log::new(qfo_log::ScrubContext::default());
        let reloads = Mutex::new(Reloads::default());
        for _ in 0..MAX_RELOADS {
            assert!(on_stopped(&log, &reloads, Stopped::OutOfMemory));
        }
        assert!(!on_stopped(&log, &reloads, Stopped::Crashed));
        let v = log.view(0, false);
        let texts: Vec<&str> = v.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts[0],
            "The window's content ran out of memory; it was reloaded (a running transfer goes on)"
        );
        assert!(texts[MAX_RELOADS].starts_with("The window's content crashed; it stopped again"));
    }
}
