//! Discord WebView2 login window.
//!
//! Spawns a dedicated OS thread (not a tokio pool thread) with a Win32 message
//! loop, opens discord.com/login inside WebView2, injects a script that polls
//! Discord's webpack TokenStore, and sends the captured token back via mpsc.
//!
//! Communication:
//!   init_tx  — sends Ok(()) once the window + webview are built, Err(msg) on failure
//!   token_tx — sends the captured token after the user logs in
//!
//! Requires WebView2 runtime (pre-installed on Windows 10 21H2+ and Windows 11).

use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Sender, SyncSender};
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::WindowBuilder;
use wry::http::Request;
use wry::WebViewBuilder;

/// Injected on every page load — polls localStorage + Discord's webpack store
/// until a valid token appears, then sends it via window.ipc.postMessage().
const INJECT: &str = r#"
(function detectToken() {
    const RE = /[A-Za-z0-9_-]{24,28}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{27,38}/;

    function trySend(val) {
        const s = String(val || '').trim();
        if (RE.test(s)) { window.ipc.postMessage(s); return true; }
        return false;
    }

    function scan() {
        // 1. localStorage — older Discord web builds
        try { if (trySend(localStorage.getItem('token'))) return; } catch (_) {}

        // 2. Discord webpack module system (current Discord web)
        try {
            const wp = window.webpackChunkdiscord_app;
            if (wp && typeof wp.push === 'function') {
                let found = null;
                wp.push([[Symbol()], {}, (require) => {
                    for (const mod of Object.values(require.c || {})) {
                        if (!mod?.exports) continue;
                        const e = mod.exports;
                        if (e.default?.getToken) { found = e.default.getToken(); if (found) break; }
                        if (e.getToken)           { found = e.getToken();         if (found) break; }
                    }
                }]);
                if (trySend(found)) return;
            }
        } catch (_) {}

        setTimeout(scan, 800);
    }

    scan();
    // Re-scan on SPA navigation (Discord is a SPA)
    const orig = history.pushState.bind(history);
    history.pushState = function() { orig(...arguments); setTimeout(scan, 1200); };
})();
"#;

/// Entry point called from the dedicated OS thread.
/// Sends Ok(()) via `init_tx` once the window is visible, Err(msg) on any setup failure.
/// Sends the captured token via `token_tx` after the user logs in.
/// Returns when the window is closed (by user or automatically after login).
pub fn run_webview(
    init_tx: SyncSender<Result<(), String>>,
    token_tx: Sender<String>,
) {
    // Create tao event loop — this sets up the Win32 message queue for this thread
    let mut event_loop = EventLoop::new();

    let window = match WindowBuilder::new()
        .with_title("Login with Discord — AutoBump")
        .with_inner_size(LogicalSize::new(980u32, 760u32))
        .with_min_inner_size(LogicalSize::new(400u32, 400u32))
        .with_resizable(true)
        .build(&event_loop)
    {
        Ok(w)  => w,
        Err(e) => { let _ = init_tx.send(Err(format!("window create: {e}"))); return; }
    };

    // Shared token slot: IPC handler writes, event loop reads
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let slot_ipc  = Arc::clone(&slot);
    let slot_loop = Arc::clone(&slot);

    let webview = match WebViewBuilder::new(&window)
        .with_url("https://discord.com/login")
        .with_initialization_script(INJECT)
        .with_ipc_handler(move |req: Request<String>| {
            let token = req.body().trim().to_string();
            if !token.is_empty() {
                tracing::info!("webview: token received via IPC");
                *slot_ipc.lock().unwrap() = Some(token);
            }
        })
        .build()
    {
        Ok(wv)  => wv,
        Err(e)  => {
            let _ = init_tx.send(Err(format!(
                "WebView2 build failed: {e}. \
                 Make sure the WebView2 Runtime is installed \
                 (https://developer.microsoft.com/en-us/microsoft-edge/webview2/)"
            )));
            return;
        }
    };

    // Window + webview are ready — notify the HTTP handler
    let _ = init_tx.send(Ok(()));
    tracing::info!("webview: Discord login window opened");

    // Pump messages until token arrives or user closes
    event_loop.run_return(|event, _, cf| {
        *cf = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(250));

        if slot_loop.lock().unwrap().is_some() {
            *cf = ControlFlow::Exit;
            return;
        }

        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            *cf = ControlFlow::Exit;
        }
    });

    // Window is now closed — ship the token if we have one
    if let Some(token) = slot.lock().unwrap().take() {
        let _ = token_tx.send(token);
    }

    // webview dropped here — WebView2 COM object released
    drop(webview);
    tracing::info!("webview: window closed");
}
