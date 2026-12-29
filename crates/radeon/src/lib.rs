//! Model of the ATI Radeon 9700 (R300) that knows neither the machine nor a
//! graphics API, and the beginning of one of the Radeon 9000 (RV250).
//!
//! Comments name two documents by AMD: the *Radeon R3xx 3D Register Reference
//! Guide* (R3xx guide, revision 1.0) and the *Radeon R5xx Acceleration* guide
//! (R5xx guide, revision 1.5), whose chapter 7.5 also describes the vertex
//! programs of the R300. "Mesa" is its r300 driver, which shows what works on
//! real cards. "Guess" marks what still has to be tried on one.

pub mod card;
pub mod device;
pub mod draw;
pub mod r200;
pub mod r300;
pub mod recording;
pub mod shader;
pub mod spirv;
pub mod texture;
pub mod tiling;
