//! `gv` finds and connects to Google Cloud VMs.
//!
//! It ships as a terminal picker (fuzzy search over projects and instances), a
//! non-interactive JSON CLI for scripts and agents (`gv list|projects|resolve|exec|cp`),
//! and this library, which exposes the same pieces. Everything shells out to the
//! `gcloud` CLI; `gv` never talks to Google APIs itself and stores no credentials.
//!
//! # Architecture
//!
//! Layers, bottom to top; each depends only on the ones before it:
//!
//! 1. [`model`]: plain data types ([`model::Project`], [`model::Instance`], [`model::Action`],
//!    [`model::GvError`]).
//! 2. [`backend`]: everything that touches the outside world: `gcloud` calls, the on-disk
//!    cache, running ssh actions, and turning raw `gcloud` stderr into friendly errors
//!    ([`backend::errors`]).
//! 3. [`search`]: the pure VM filter (fuzzy match and ranking) used by [`tui`] and [`agent`].
//! 4. [`tui`] (pure `App` state, rendering, and the connect flow) and [`agent`] (the JSON
//!    CLI) both build on `backend` and `model`.
//! 5. [`cli`]: argument parsing and dispatch; the `gv` binary just calls [`cli::main`].
//!
//! # Example
//!
//! Needs an installed and authenticated `gcloud`, so it is not run as a doc-test:
//!
//! ```ignore
//! use gv::backend;
//!
//! if let Some(project) = backend::current_project() {
//!     for vm in backend::fetch_instances(&project)? {
//!         println!("{} {} {}", vm.name, vm.zone, vm.status);
//!     }
//! }
//! # anyhow::Ok(())
//! ```

#![warn(missing_docs)]

pub mod agent;
pub mod backend;
pub mod cli;
pub mod model;
pub mod search;
pub mod skill;
pub mod tui;
