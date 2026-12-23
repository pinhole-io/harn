//! Shared adapters that connect Porque's ideas engine to Charlotte and Bubblewrap.
//!
//! Mancer links `harn`, so both hosts share [`CharlotteIdeaResearcher`],
//! [`BubblewrapIdeaTester`], and [`build_ideas_engine`].

mod researcher;
mod tester;

use std::sync::Arc;

pub use researcher::CharlotteIdeaResearcher;
pub use tester::BubblewrapIdeaTester;

/// Construct a [`porque::ideas::IdeasEngine`] backed by Charlotte and Bubblewrap.
pub fn build_ideas_engine(state: &porque::AppState) -> Result<porque::ideas::IdeasEngine, String> {
    let researcher = CharlotteIdeaResearcher::from_porque_config(&state.config)?;
    let tester = BubblewrapIdeaTester::new();
    state
        .ideas_engine(Arc::new(researcher), Arc::new(tester))
        .map_err(|err| crate::fault::safe_error(&err))
}
