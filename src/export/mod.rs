//! Reading an export's items zips on this computer (`docs/SPEC.md`
//! sections 4.8 and 4.11). `index` is `export index`, over the join of
//! `join`; `read` is `export read`; `attachment` is `export attachment`;
//! `document` is `export document`.

pub mod attachment;
pub mod document;
pub mod hits;
pub mod index;
pub mod join;
pub mod read;
