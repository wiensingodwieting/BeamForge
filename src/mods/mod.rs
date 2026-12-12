mod metadata;

pub(crate) use metadata::{format_size, parse_mod_zip, ModMeta};

pub(crate) mod archive;
mod preview;
mod zip_budget;
pub(crate) use preview::extract_zip_preview;

pub(crate) mod catalog;

mod cache;
pub(crate) use cache::PreviewCache;
