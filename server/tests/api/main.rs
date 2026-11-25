//! Integration tests: the real server against a real PostgreSQL. See `support` for the
//! fixture and how tests skip without Docker. The log-capture test is its own binary
//! (`tests/logs.rs`) because it installs a global subscriber. Run with `just test-server`.

mod support;

mod admin;
mod approval;
mod certs;
mod contacts;
mod events;
mod holds;
mod http;
mod invites;
mod jobs;
mod live;
mod login;
mod presence;
mod push;
mod recovery;
mod register;
mod relay;
mod transfers;
