//! Wake-word spike: openWakeWord and open-vocabulary keyword spotting
//! (sherpa-onnx zipformer) on plain ONNX Runtime, plus speaker
//! verification, measured the way a resident listener would run.

pub mod audio;
pub mod fbank;
pub mod kws;
pub mod oww;
pub mod ortrt;
pub mod spk;
pub mod sys;
pub mod vad;
