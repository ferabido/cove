//! The package formats of M46 over HTTP: the requests the real clients send (recorded or written by hand
//! after the protocols Gitea implements), against a test server. Real client runs are in
//! `scripts/packages-clients.sh`.

mod formats;

mod alpine;
mod arch;
mod cargo;
mod chef;
mod composer;
mod conan;
mod conda;
mod cran;
mod debian;
mod go;
mod helm;
mod maven;
mod npm;
mod nuget;
mod pub_dart;
mod pypi;
mod rpm;
mod rubygems;
mod swift;
mod vagrant;
