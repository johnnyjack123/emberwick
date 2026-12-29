//! The assistant's backend, shared by the pill (`emberwick.exe --assist`) and the client
//! app, which continues conversations from the history: which provider answers (the
//! local one while there is no internet, if the user wants that), the web tools, the
//! request, what an answer cost, the list of sources, the history writer, dictation and
//! reading answers aloud.

pub mod backend;
pub mod history;
pub mod meta;
pub mod read_aloud;
pub mod request;
pub mod sources;
pub mod voice;
pub mod web;

pub use backend::Backend;
