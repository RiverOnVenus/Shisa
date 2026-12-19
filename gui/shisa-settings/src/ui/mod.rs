pub mod app;
pub mod components;
pub mod diagnostics;
pub mod file_changes;
pub mod restore;
use crate::backend::SettingsBackend;
use crate::icons::ResolvedIcon;
use futures_util::stream::{self, StreamExt};
use std::sync::Arc;

const ICON_CONCURRENCY: usize = 8;

/// Resolve several icons with bounded concurrency, so a cold window does not
/// start one blocking worker thread per row.
pub async fn load_icon_batch(
    backend: Arc<dyn SettingsBackend>,
    names: Vec<String>,
    pixels: u32,
) -> Vec<(String, Option<ResolvedIcon>)> {
    stream::iter(names)
        .map(|name| {
            let backend = backend.clone();
            async move {
                let icon = backend.icon(name.clone(), pixels).await;
                (name, icon)
            }
        })
        .buffer_unordered(ICON_CONCURRENCY)
        .collect()
        .await
}
