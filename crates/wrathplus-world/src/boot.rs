//! The tuned Bevy boot: the `DefaultPlugins` set every WrathPlus binary stands on. The engine tuning
//! is shared; the `Window` is the caller's.

use bevy::app::{PluginGroupBuilder, TaskPoolOptions, TaskPoolPlugin};
use bevy::prelude::*;

use crate::thread_qos;

/// `DefaultPlugins` with WrathPlus's engine tuning applied, around the caller's primary window.
pub fn tuned_default_plugins(primary_window: Window) -> PluginGroupBuilder {
    let headless = crate::headless::active();
    let group = DefaultPlugins
        .set(WindowPlugin {
            primary_window: Some(if headless {
                crate::headless::window(primary_window)
            } else {
                primary_window
            }),
            ..default()
        })
        // Deliberately no `AssetPlugin::file_path`: a baked source path resolves only on the build
        // machine. Every shader is embedded (`embedded://<crate>/shaders/…`), so no root is read.
        // Quiet wgpu/naga; the ring keeps the last stderr lines for the crash report (`log_ring`).
        .set(bevy::log::LogPlugin {
            filter: "wgpu=error,naga=warn".into(),
            custom_layer: |_| Some(Box::new(crate::log_ring::LogRing)),
            ..default()
        })
        // Asset loads parse synchronously on the IO pool, and Bevy's default 4 threads saturate on
        // a dense teleport. Workers spawn at default QoS, behind any background build:
        // compute is user-interactive, IO and async compute user-initiated, and
        // `ThreadQosPlugin` promotes the render thread from inside.
        .set(TaskPoolPlugin {
            task_pool_options: TaskPoolOptions {
                io: bevy::app::TaskPoolThreadAssignmentPolicy {
                    min_threads: 2,
                    max_threads: 8,
                    percent: 0.5,
                    on_thread_spawn: Some(std::sync::Arc::new(|| {
                        thread_qos::promote_current_thread(thread_qos::QosClass::UserInitiated)
                    })),
                    on_thread_destroy: None,
                },
                async_compute: bevy::app::TaskPoolThreadAssignmentPolicy {
                    on_thread_spawn: Some(std::sync::Arc::new(|| {
                        thread_qos::promote_current_thread(thread_qos::QosClass::UserInitiated)
                    })),
                    ..TaskPoolOptions::default().async_compute
                },
                compute: bevy::app::TaskPoolThreadAssignmentPolicy {
                    on_thread_spawn: Some(std::sync::Arc::new(|| {
                        thread_qos::promote_current_thread(thread_qos::QosClass::UserInteractive)
                    })),
                    // `WOW_THREADS=1` serialises the frame's systems, a diagnostic: a defect that
                    // survives it is not a race between two systems.
                    max_threads: match std::env::var("WOW_THREADS").ok().as_deref() {
                        Some("1") => 1,
                        _ => TaskPoolOptions::default().compute.max_threads,
                    },
                    // Compute is assigned last, from what IO (50 %) and async compute leave: 3 of
                    // 14 cores on an M4 Pro, so `par_iter` systems (animation, visibility) ran
                    // mostly on the main thread. At least half the cores; IO idles between loads.
                    // `WOW_COMPUTE_MIN=<n>` overrides (0: Bevy's remainder).
                    min_threads: match std::env::var("WOW_THREADS").ok().as_deref() {
                        Some("1") => 1,
                        _ => std::env::var("WOW_COMPUTE_MIN")
                            .ok()
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(bevy::tasks::available_parallelism() / 2)
                            .max(1),
                    },
                    ..TaskPoolOptions::default().compute
                },
                ..default()
            },
        })
        // Sound is kira behind our own mixer; `bevy_audio` is off by feature (workspace
        // `Cargo.toml`). Kept though they look idle: gizmos (bowstring, fishing line), sprites (the
        // FrameXML quad pass), picking, TextPlugin (glue text), PostProcessPlugin (glow bloom) and
        // ScenePlugin (avian's collider backend reads `WorldInstanceSpawner`); the ForwardDecal family is
        // registered inside `PbrPlugin::build`, so it cannot be disabled on its own.
        //
        // M2/WMO/ADT load through our own `mpq://` loaders; there is no glTF.
        .disable::<bevy::gltf::GltfPlugin>()
        // No bevy AA: no Fxaa/TAA/SMAA/CAS component anywhere (MSAA is core render, unaffected).
        .disable::<bevy::anti_alias::AntiAliasPlugin>()
        // No gamepad input; 1.12's bindings are keyboard/mouse.
        .disable::<bevy::gilrs::GilrsPlugin>();
    // Metal validation on streamed glTF scenes caught invalid reads from Bevy's
    // mesh bin and bindless material tables. Keep compressed textures enabled.
    #[cfg(target_os = "macos")]
    let group = if std::env::var_os("WRATHPLUS_CUSTOM_GLTF").is_some() {
        use bevy::render::settings::{RenderCreation, WgpuFeatures, WgpuSettings};
        group
            .add(cpu_mesh_preparation)
            .set(bevy::render::RenderPlugin {
                render_creation: RenderCreation::Automatic(Box::new(WgpuSettings {
                    disabled_features: Some(WgpuFeatures::TEXTURE_BINDING_ARRAY),
                    ..default()
                })),
                ..default()
            })
    } else {
        group
    };
    // Spike: our own glTF art (`wrathplus_app_world::custom_gltf`) brings the loader back.
    let group = if std::env::var_os("WRATHPLUS_CUSTOM_GLTF").is_some() {
        group.enable::<bevy::gltf::GltfPlugin>()
    } else {
        group
    };
    // Headless (`WOW_HEADLESS=1`): no winit, so no OS window; frames go to an image on a timer.
    if headless {
        group
            .disable::<bevy::winit::WinitPlugin>()
            .add(crate::headless::HeadlessPlugin)
    } else {
        group
    }
}

/// MeshPlugin chooses the builder at finish. RenderStartup probes the adapter
/// again on initialisation and recovery, so keep the batch sets in sync too.
#[cfg(target_os = "macos")]
fn cpu_mesh_preparation(app: &mut App) {
    use bevy::render::batching::gpu_preprocessing::{
        GpuPreprocessingMode, GpuPreprocessingSupport,
    };
    use bevy::render::{RenderApp, RenderStartup, init_gpu_resource};

    let Some(render) = app.get_sub_app_mut(RenderApp) else {
        return;
    };
    render.insert_resource(GpuPreprocessingSupport {
        max_supported_mode: GpuPreprocessingMode::None,
    });
    render.add_systems(
        RenderStartup,
        (|mut support: ResMut<GpuPreprocessingSupport>| {
            support.max_supported_mode = GpuPreprocessingMode::None;
            info!("Metal: CPU mesh preparation and per-material bindings");
        })
        .after(init_gpu_resource::<GpuPreprocessingSupport>),
    );
}
