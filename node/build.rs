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

use substrate_build_script_utils::{generate_cargo_keys, rerun_if_git_head_changed};

fn main() {
	generate_cargo_keys();

	rerun_if_git_head_changed();

	// Release images set this to turn on compile-time guards against test code (main.rs).
	println!("cargo::rustc-check-cfg=cfg(production_build)");
	println!("cargo::rerun-if-env-changed=MIDNIGHT_PRODUCTION_BUILD");
	if std::env::var("MIDNIGHT_PRODUCTION_BUILD").as_deref() == Ok("1") {
		println!("cargo::rustc-cfg=production_build");
	}
}
