//! Wake-word spike: openWakeWord and open-vocabulary keyword spotting
//! (sherpa-onnx zipformer) on plain ONNX Runtime, plus speaker
//! verification, measured the way a resident listener would run.

pub mod audio;
pub mod ctc;
pub mod fbank;
pub mod g2p;
pub mod kwspot;
pub mod kws;
pub mod oww;
pub mod ortrt;
pub mod parakeet;
pub mod spk;
pub mod sys;
pub mod vad;
