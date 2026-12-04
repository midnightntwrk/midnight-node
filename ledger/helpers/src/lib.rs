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

mod utils;

pub use utils::find_dependency_version;

/// Whether the `test-utils` feature is on. Feature unification means any crate in the
/// build can turn it on, so production builds assert on this (see `node/src/main.rs`).
pub const TEST_UTILS_ENABLED: bool = cfg!(feature = "test-utils");

pub mod ledger_10;
pub mod ledger_8;
pub mod ledger_9;

pub use ledger_10 as latest;

pub mod fork;

pub use latest::*;
