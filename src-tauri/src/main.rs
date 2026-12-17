// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::Manager;

#[derive(Debug, Default, PartialEq, Eq)]
struct LinuxImeOverrides {
    gdk_backend: Option<String>,
    gtk_im_module: Option<String>,
}

struct LinuxImeEnv<'a> {
    appdir: Option<&'a str>,
    wayland_display: Option<&'a str>,
    gdk_backend: Option<&'a str>,
    override_gdk_backend: Option<&'a str>,
    gtk_im_module: Option<&'a str>,
    immodules_cache: Option<&'a str>,
    xmodifiers: Option<&'a str>,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn immodule_cache_contains(cache_content: &str, module_id: &str) -> bool {
    let quoted_prefix = format!("\"{module_id}\" ");
    cache_content
        .lines()
        .map(str::trim_start)
        .any(|line| line.starts_with(&quoted_prefix) || line == format!("\"{module_id}\""))
}

fn resolve_linux_appimage_ime_overrides(env: LinuxImeEnv<'_>) -> LinuxImeOverrides {
    if non_empty(env.appdir).is_none() {
        return LinuxImeOverrides::default();
    }

    let mut overrides = LinuxImeOverrides::default();
    let has_wayland = non_empty(env.wayland_display).is_some();

    if let Some(custom_backend) = non_empty(env.override_gdk_backend) {
        overrides.gdk_backend = Some(custom_backend.to_string());
    } else if has_wayland && non_empty(env.gdk_backend) == Some("x11") {
        // linuxdeploy-plugin-gtk.sh 預設寫死 GDK_BACKEND=x11，導致 Wayland
        // 工作階段無法使用原生 text-input-v3（im-wayland.so）輸入中文。
        overrides.gdk_backend = Some("wayland,x11".to_string());
    }

    let effective_backend = overrides
        .gdk_backend
        .as_deref()
        .or_else(|| non_empty(env.gdk_backend));
    let using_wayland = has_wayland && effective_backend != Some("x11");

    if let Some(im_module) = non_empty(env.gtk_im_module) {
        let supported = env
            .immodules_cache
            .map(|cache| immodule_cache_contains(cache, im_module))
            .unwrap_or(false);
        if !supported {
            if using_wayland && im_module != "wayland" {
                overrides.gtk_im_module = Some("wayland".to_string());
            } else if !using_wayland && non_empty(env.xmodifiers).is_some() && im_module != "xim"
            {
                overrides.gtk_im_module = Some("xim".to_string());
            }
        }
    }

    overrides
}

#[cfg(target_os = "linux")]
fn configure_linux_appimage_ime() {
    let appdir = std::env::var("APPDIR").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let gdk_backend = std::env::var("GDK_BACKEND").ok();
    let override_gdk_backend = std::env::var("ONVIF_VIEWER_GDK_BACKEND").ok();
    let gtk_im_module = std::env::var("GTK_IM_MODULE").ok();
    let xmodifiers = std::env::var("XMODIFIERS").ok();
    let immodules_cache = std::env::var("GTK_IM_MODULE_FILE")
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok());

    let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
        appdir: appdir.as_deref(),
        wayland_display: wayland_display.as_deref(),
        gdk_backend: gdk_backend.as_deref(),
        override_gdk_backend: override_gdk_backend.as_deref(),
        gtk_im_module: gtk_im_module.as_deref(),
        immodules_cache: immodules_cache.as_deref(),
        xmodifiers: xmodifiers.as_deref(),
    });

    if let Some(backend) = overrides.gdk_backend {
        std::env::set_var("GDK_BACKEND", backend);
    }
    if let Some(im_module) = overrides.gtk_im_module {
        std::env::set_var("GTK_IM_MODULE", im_module);
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    configure_linux_appimage_ime();

    let stream_pool = std::sync::Arc::new(onvif_viewer_lib::StreamPool::new());

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(stream_pool)
        .manage(onvif_viewer_lib::PreviewCancellation::default())
        .invoke_handler(tauri::generate_handler![
            onvif_viewer_lib::discover_onvif_cameras,
            onvif_viewer_lib::scan_onvif_range,
            onvif_viewer_lib::get_stream_uri,
            onvif_viewer_lib::list_cameras,
            onvif_viewer_lib::save_camera,
            onvif_viewer_lib::delete_camera,
            onvif_viewer_lib::update_camera_info,
            onvif_viewer_lib::backup_cameras,
            onvif_viewer_lib::preview_restore_cameras,
            onvif_viewer_lib::restore_cameras,
            onvif_viewer_lib::test_camera_connection,
            onvif_viewer_lib::diagnose_camera,
            onvif_viewer_lib::start_preview,
            onvif_viewer_lib::stop_preview,
            onvif_viewer_lib::stop_stream,
            onvif_viewer_lib::check_ffmpeg,
            onvif_viewer_lib::get_app_version,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                let pool = app_handle.state::<std::sync::Arc<onvif_viewer_lib::StreamPool>>();
                pool.stop_all_sync();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{resolve_linux_appimage_ime_overrides, LinuxImeEnv, LinuxImeOverrides};

    const SAMPLE_CACHE: &str = r#"
"im-wayland.so"
"wayland" "Wayland" "gtk30" "/usr/share/locale" ""
"im-xim.so"
"xim" "X Input Method" "gtk30" "/usr/share/locale" "ko:ja:th:zh"
"#;

    #[test]
    fn non_appimage_environment_is_left_untouched() {
        let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
            appdir: None,
            wayland_display: Some("wayland-1"),
            gdk_backend: Some("x11"),
            override_gdk_backend: None,
            gtk_im_module: Some("fcitx"),
            immodules_cache: Some(SAMPLE_CACHE),
            xmodifiers: Some("@im=fcitx"),
        });

        assert_eq!(overrides, LinuxImeOverrides::default());
    }

    #[test]
    fn appimage_on_wayland_restores_wayland_backend_from_forced_x11() {
        let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
            appdir: Some("/tmp/.mount_ONVIF"),
            wayland_display: Some("wayland-1"),
            gdk_backend: Some("x11"),
            override_gdk_backend: None,
            gtk_im_module: None,
            immodules_cache: Some(SAMPLE_CACHE),
            xmodifiers: None,
        });

        assert_eq!(
            overrides,
            LinuxImeOverrides {
                gdk_backend: Some("wayland,x11".to_string()),
                gtk_im_module: None,
            }
        );
    }

    #[test]
    fn appimage_on_wayland_falls_back_missing_im_module_to_wayland() {
        let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
            appdir: Some("/tmp/.mount_ONVIF"),
            wayland_display: Some("wayland-1"),
            gdk_backend: Some("x11"),
            override_gdk_backend: None,
            gtk_im_module: Some("fcitx"),
            immodules_cache: Some(SAMPLE_CACHE),
            xmodifiers: Some("@im=fcitx"),
        });

        assert_eq!(
            overrides,
            LinuxImeOverrides {
                gdk_backend: Some("wayland,x11".to_string()),
                gtk_im_module: Some("wayland".to_string()),
            }
        );
    }

    #[test]
    fn appimage_on_x11_falls_back_missing_im_module_to_xim() {
        let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
            appdir: Some("/tmp/.mount_ONVIF"),
            wayland_display: None,
            gdk_backend: Some("x11"),
            override_gdk_backend: None,
            gtk_im_module: Some("fcitx"),
            immodules_cache: Some(SAMPLE_CACHE),
            xmodifiers: Some("@im=fcitx"),
        });

        assert_eq!(
            overrides,
            LinuxImeOverrides {
                gdk_backend: None,
                gtk_im_module: Some("xim".to_string()),
            }
        );
    }

    #[test]
    fn manual_gdk_backend_override_takes_precedence() {
        let overrides = resolve_linux_appimage_ime_overrides(LinuxImeEnv {
            appdir: Some("/tmp/.mount_ONVIF"),
            wayland_display: Some("wayland-1"),
            gdk_backend: Some("x11"),
            override_gdk_backend: Some("x11"),
            gtk_im_module: Some("fcitx"),
            immodules_cache: Some(SAMPLE_CACHE),
            xmodifiers: Some("@im=fcitx"),
        });

        assert_eq!(
            overrides,
            LinuxImeOverrides {
                gdk_backend: Some("x11".to_string()),
                gtk_im_module: Some("xim".to_string()),
            }
        );
    }
}
