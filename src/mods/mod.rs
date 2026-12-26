mod metadata;

pub(crate) use metadata::{format_size, parse_mod_zip, ModMeta};

pub(crate) mod archive;
mod preview;
mod zip_budget;
#[cfg(test)]
pub(crate) use preview::extract_zip_preview;
pub(crate) use preview::{
    extract_session_preview, prefer_raw_previews, read_session_preview, SESSION_PREVIEW_BUDGET,
};

pub(crate) mod catalog;
pub(crate) mod duplicates;

mod cache;
pub(crate) use cache::PreviewCache;
