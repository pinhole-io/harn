//! Verifier types live in `jig`. Coding verifiers stay in the coding plugin.

#[cfg(test)]
pub(crate) use jig::control::UNCHECKED_ID;
pub(crate) use jig::control::{
    CODE_ID, CONFIG_ID, Verifier, VerifierRegistry, VerifyResult,
};
