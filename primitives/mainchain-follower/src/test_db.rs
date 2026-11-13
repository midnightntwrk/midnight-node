// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Throwaway Postgres databases for tests, as in `partner-chains-db-sync-data-sources`.

use sqlx::{PgPool, migrate::Migrator};
use std::path::Path;
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{IntoContainerPort, WaitFor},
	runners::AsyncRunner,
};

const READY_MSG: &str = "database system is ready to accept connections";

/// Postgres container owned by a single test. It is removed when dropped, including on panic.
pub(crate) type TestDb = ContainerAsync<GenericImage>;

/// Starts a fresh Postgres and applies the migrations from `migrations_dir`
/// (relative to the crate root).
pub(crate) async fn test_db(migrations_dir: &str) -> (PgPool, TestDb) {
	let (pool, container) = empty_test_db().await;
	let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(migrations_dir);
	Migrator::new(dir).await.unwrap().run(&pool).await.unwrap();
	(pool, container)
}

pub(crate) async fn empty_test_db() -> (PgPool, TestDb) {
	// The entrypoint logs the readiness message on stdout for its temporary init server
	// and on stderr for the final one.
	let container = GenericImage::new("postgres", "17.2")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(READY_MSG))
		.with_wait_for(WaitFor::message_on_stdout(READY_MSG))
		.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
		.with_cmd(["postgres", "-c", "fsync=off"])
		.start()
		.await
		.expect("failed to start postgres container");
	let url = format!(
		"postgres://postgres@{}:{}/postgres",
		container.get_host().await.unwrap(),
		container.get_host_port_ipv4(5432).await.unwrap()
	);
	let pool = PgPool::connect(&url).await.unwrap();
	(pool, container)
}
