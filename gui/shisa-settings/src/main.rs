use gpui_kit::*;
use shisa_settings::assets::ShisaAssets;
use shisa_settings::backend::{
    AppearanceUpdate, Bus, LiveBackend, SettingsBackend, spawn_appearance_watch, spawn_lock_watch,
};
use shisa_settings::single_instance::{self, Activation, Launch, SingleInstance};
use shisa_settings::state::SchemeTracker;
use shisa_settings::theme::apply_theme;
use shisa_settings::ui::app::SettingsView;
use shisa_settings::ui::restore::{OpenSettingsCallback, RestoreView};
use std::sync::Arc;

fn options(restore: bool, cx: &App) -> WindowOptions {
    let frame = |width: f32, height: f32| size(px(width + 40.0), px(height + 40.0));
    let initial = if restore {
        frame(384.0, 400.0)
    } else {
        frame(940.0, 620.0)
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, initial, cx))),
        window_min_size: Some(if restore {
            size(px(384.0), px(400.0))
        } else {
            size(px(760.0), px(520.0))
        }),
        is_resizable: !restore,
        titlebar: None,
        window_decorations: Some(WindowDecorations::Client),
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("io.github.RiverOnVenus.Shisa".into()),
        ..Default::default()
    }
}

async fn open(
    restore: bool,
    backend: Arc<dyn SettingsBackend>,
    show_settings: OpenSettingsCallback,
    cx: &mut AsyncApp,
) -> Result<AnyWindowHandle> {
    if restore {
        cx.update(|cx| {
            gpui_kit::open_window(options(true, cx), cx, move |window, cx| {
                cx.new(|cx| RestoreView::new(backend, show_settings, window, cx))
            })
        })
        .await
        .map(|(handle, _)| handle)
    } else {
        cx.update(|cx| {
            gpui_kit::open_window(options(false, cx), cx, move |window, cx| {
                cx.new(|cx| SettingsView::new(backend, window, cx))
            })
        })
        .await
        .map(|(handle, _)| handle)
    }
}

fn follow_theme(cx: &mut App) {
    let fallback = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    apply_theme(fallback, None, cx);
    let (sender, updates) = async_channel::unbounded();
    spawn_appearance_watch(sender);
    let mut scheme = SchemeTracker::new(Some(fallback));
    cx.spawn(async move |cx| {
        while let Ok(update) = updates.recv().await {
            let next = match update {
                AppearanceUpdate::Initial(value) => scheme.apply_initial_read(value),
                AppearanceUpdate::Changed(value) => scheme.apply_signal(value.or(Some(fallback))),
            };
            if let Some(dark) = next {
                cx.update(|cx| apply_theme(dark, None, cx));
            }
        }
    })
    .detach();
}

fn main() {
    let launch = Launch::from_args(std::env::args_os().skip(1));
    let (requests, activations, guard) = match single_instance::acquire(launch) {
        SingleInstance::ActivatedExisting | SingleInstance::AlreadyRunning => return,
        SingleInstance::Failed(error) => {
            eprintln!("Shisa: {error}");
            std::process::exit(1);
        }
        SingleInstance::Primary {
            requests,
            activations,
            _guard,
        } => (requests, activations, _guard),
    };
    let bus = Bus::default();
    let backend = Arc::new(LiveBackend::new(bus.clone()));
    let lock_backend = backend.clone();
    spawn_lock_watch(
        bus,
        Arc::new(move || lock_backend.retains_authorization()),
        Arc::new(|| std::process::exit(0)),
    );
    backend.prewarm();
    gpui_kit::application()
        .with_assets(ShisaAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            follow_theme(cx);
            let close_backend = backend.clone();
            cx.on_window_closed(move |cx, _| {
                if cx.windows().is_empty() && close_backend.retains_authorization() {
                    cx.quit();
                }
            })
            .detach();
            let show_settings: OpenSettingsCallback = Arc::new(move || {
                let requests = requests.clone();
                Box::pin(async move {
                    let (reply, response) = futures_channel::oneshot::channel();
                    requests
                        .send(Activation {
                            restore: false,
                            reply: Some(reply),
                        })
                        .await
                        .map_err(|err| err.to_string())?;
                    response.await.map_err(|err| err.to_string())?
                })
            });
            cx.spawn(async move |cx| {
                let _guard = guard;
                let mut handles: [Option<AnyWindowHandle>; 2] = [None, None];
                let mut pending = match launch {
                    Launch::Background => None,
                    Launch::Settings => Some(Activation {
                        restore: false,
                        reply: None,
                    }),
                    Launch::Restore => Some(Activation {
                        restore: true,
                        reply: None,
                    }),
                };
                loop {
                    let request = match pending.take() {
                        Some(request) => request,
                        None => match activations.recv().await {
                            Ok(next) => next,
                            Err(_) => break,
                        },
                    };
                    let slot = &mut handles[usize::from(request.restore)];
                    let activated = slot.is_some_and(|handle| {
                        cx.update_window(handle, |_, window, _| window.activate_window())
                            .is_ok()
                    });
                    let result = if activated {
                        Ok(())
                    } else {
                        open(request.restore, backend.clone(), show_settings.clone(), cx)
                            .await
                            .map(|handle| *slot = Some(handle))
                            .map_err(|err| err.to_string())
                    };
                    if let Err(error) = &result {
                        eprintln!("Shisa: {error}");
                        if cx.update(|cx| cx.windows().is_empty()) {
                            cx.update(|cx| cx.quit());
                            break;
                        }
                    }
                    if let Some(reply) = request.reply {
                        let _ = reply.send(result);
                    }
                }
            })
            .detach();
        });
}
