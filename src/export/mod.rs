//! Reading an export's items zips on this computer (`docs/SPEC.md`
//! sections 4.8 and 4.11). `index` is `export index`, over the join of
//! `join` and `pst`; `read` is `export read`; `attachment` is `export attachment`;
//! `document` is `export document`; `transcript` reads Teams transcripts; `untrusted_file` marks a file written
//! out of an export as coming from elsewhere.

pub mod attachment;
pub mod document;
pub mod hits;
pub mod index;
pub mod join;
pub mod pst;
pub mod read;
pub mod transcript;
pub mod untrusted_file;
