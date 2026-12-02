// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! GC-root tagging as ordinary content-addressed data.
//!
//! A [`TaggedRoot`] wraps a value with the number of its block in a regular DAG node, and the
//! *wrapper* is persisted as the GC root, so the reason a state is retained lives in the data.
//! Serves every ledger generation (`ledger_8`, `ledger_9`, `ledger_10`), which share one storage-core arena.
//!
//! The on-disk payload is frozen: `b"tagged-root[v1]" ++ u32_le(block)`, with the value as the
//! single child. Wrappers are recognised by that prefix and shape without
//! deserializing the root's type. The only other roots are contract state nodes
//! (`ChildRef`), whose payloads start with a variant index below 5, are empty, or have no
//! children, so none matches.

use ledger_storage_ledger_8::{
	Storable, Storage,
	arena::{Arena, ArenaHash, ArenaKey, Sp},
	backend::OnDiskObject,
	db::{DB, InMemoryDB},
	storable::{Loader, WellBehavedHasher},
};
use midnight_serialize::Serializable;
use std::io::{Error, ErrorKind, Read, Write};

/// Payload prefix identifying wrapper nodes.
const MAGIC: [u8; 15] = *b"tagged-root[v1]";

/// A GC-root wrapper retaining `inner` together with the number of its block.
pub struct TaggedRoot<T: Storable<D>, D: DB> {
	/// The number of the block whose state `inner` is.
	pub block: u32,
	/// The retained value.
	pub inner: Sp<T, D>,
}

impl<T: Storable<D>, D: DB> Clone for TaggedRoot<T, D> {
	fn clone(&self) -> Self {
		TaggedRoot { block: self.block, inner: self.inner.clone() }
	}
}

impl<T: Storable<D>, D: DB> Storable<D> for TaggedRoot<T, D> {
	fn children(&self) -> Vec<ArenaKey<D::Hasher>> {
		vec![self.inner.as_child()]
	}

	fn to_binary_repr<W: Write>(&self, writer: &mut W) -> Result<(), Error> {
		writer.write_all(&MAGIC)?;
		writer.write_all(&self.block.to_le_bytes())
	}

	fn from_binary_repr<R: Read>(
		reader: &mut R,
		child_nodes: &mut impl Iterator<Item = ArenaKey<D::Hasher>>,
		loader: &impl Loader<D>,
	) -> Result<Self, Error> {
		let mut magic = [0u8; MAGIC.len()];
		reader.read_exact(&mut magic)?;
		if magic != MAGIC {
			return Err(Error::new(ErrorKind::InvalidData, "not a tagged-root node"));
		}
		let mut block = [0u8; 4];
		reader.read_exact(&mut block)?;
		let inner = loader.get_next(child_nodes)?;
		loader.do_check(TaggedRoot { block: u32::from_le_bytes(block), inner })
	}
}

/// Length of a wrapper payload: [`MAGIC`] and the block number.
const PAYLOAD_LEN: usize = MAGIC.len() + 4;

/// The start of a wrapper node's serialization up to its block number: `OnDiskObject`
/// serializes its payload (`data`, crate-private in storage-core) first, as a `Vec<u8>` with a
/// length prefix, so this is the prefix for a payload of exactly [`PAYLOAD_LEN`] bytes followed
/// by [`MAGIC`]. The block number's 4 bytes come right after it.
static WRAPPER_HEADER: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
	let mut payload = MAGIC.to_vec();
	payload.extend_from_slice(&[0; 4]);
	let mut buf = Vec::new();
	payload.serialize(&mut buf).expect("serializing into a Vec cannot fail");
	buf.truncate(buf.len() - 4);
	buf
});

/// A writer that keeps the first `N` bytes and fails once they are full, so a serialization
/// stops right after the part that is needed.
struct Prefix<const N: usize> {
	buf: [u8; N],
	len: usize,
}

impl<const N: usize> Write for Prefix<N> {
	fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
		let n = data.len().min(N - self.len);
		if n == 0 && !data.is_empty() {
			return Err(Error::new(ErrorKind::WriteZero, "prefix full"));
		}
		self.buf[self.len..self.len + n].copy_from_slice(&data[..n]);
		self.len += n;
		Ok(n)
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}

/// Parse `(block, inner hash)` out of a raw node, if the node is a wrapper. Serializes only the
/// node's first bytes: the scan runs this for every GC root at each finalization.
pub(crate) fn parse_wrapper<H: WellBehavedHasher>(
	obj: &OnDiskObject<H>,
) -> Option<(u32, ArenaHash<H>)> {
	// Room for the header and the block number, whatever the length prefix's size.
	const CAP: usize = PAYLOAD_LEN + 16;
	if obj.children.len() != 1 {
		return None;
	}
	let header = &WRAPPER_HEADER[..];
	let mut prefix = Prefix::<CAP> { buf: [0; CAP], len: 0 };
	// Stops with an error once the prefix is full; only the bytes written so far matter.
	let _ = obj.serialize(&mut prefix);
	let got = &prefix.buf[..prefix.len];
	let block = got.strip_prefix(header)?.get(..4)?.try_into().ok()?;
	Some((u32::from_le_bytes(block), obj.children[0].hash().clone()))
}

/// Block number for a state whose block is unknown: a wrapper tagged with it is never released.
pub const UNKNOWN_BLOCK: u32 = u32::MAX;

/// Storage key of `frame_system::Number`.
pub fn system_number_key() -> Vec<u8> {
	use frame_support::{StorageHasher, Twox128};
	let mut key = Twox128::hash(b"System").to_vec();
	key.extend_from_slice(&Twox128::hash(b"Number"));
	key
}

/// `frame_system::Number` as the block being executed holds it: the block's own number in
/// `on_finalize`, the previous block's before `System::initialize` (runtime-upgrade
/// migrations). [`UNKNOWN_BLOCK`] when it is missing or malformed.
pub fn overlay_block_number(ext: &mut dyn sp_externalities::Externalities) -> u32 {
	// SCALE little-endian: `u32` in the runtime, `u64` in some test runtimes.
	let number = ext.storage(&system_number_key()).and_then(|bytes| match bytes.len() {
		4 => Some(u32::from_le_bytes(bytes.try_into().ok()?)),
		8 => u32::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok(),
		_ => None,
	});
	match number {
		Some(n) if n != UNKNOWN_BLOCK => n,
		other => {
			log::warn!(
				target: "midnight::ledger_gc",
				"System::Number unavailable while persisting a ledger state ({other:?}); it will \
				 never be released"
			);
			UNKNOWN_BLOCK
		},
	}
}

/// Persist `inner` under `block` and return the wrapper, the GC root that retains `inner`. The
/// same `(block, inner)` yields the same content-addressed wrapper and bumps its persist count.
pub fn persist_tagged<T: Storable<D>, D: DB>(
	arena: &Arena<D>,
	block: u32,
	inner: &Sp<T, D>,
) -> Sp<TaggedRoot<T, D>, D> {
	let mut sp = arena.alloc(TaggedRoot { block, inner: inner.clone() });
	sp.persist();
	sp
}

/// The hash of the wrapper [`persist_tagged`] creates for `block` around the value whose key is
/// `inner`. Computed in a throwaway in-memory arena, so nothing is allocated or tracked in the
/// shared one and the value need not be loaded.
pub fn wrapper_hash<H: WellBehavedHasher>(block: u32, inner: ArenaKey<H>) -> ArenaHash<H> {
	/// [`TaggedRoot`]'s payload and child list, with the child as a bare key.
	#[derive(Clone)]
	struct Shape<H: WellBehavedHasher> {
		block: u32,
		inner: ArenaKey<H>,
	}

	impl<H: WellBehavedHasher> Storable<InMemoryDB<H>> for Shape<H> {
		fn children(&self) -> Vec<ArenaKey<H>> {
			vec![self.inner.clone()]
		}

		fn to_binary_repr<W: Write>(&self, writer: &mut W) -> Result<(), Error> {
			writer.write_all(&MAGIC)?;
			writer.write_all(&self.block.to_le_bytes())
		}

		fn from_binary_repr<R: Read>(
			_reader: &mut R,
			_child_nodes: &mut impl Iterator<Item = ArenaKey<H>>,
			_loader: &impl Loader<InMemoryDB<H>>,
		) -> Result<Self, Error> {
			Err(Error::new(ErrorKind::Unsupported, "wrapper shapes are never loaded"))
		}
	}

	Storage::new(0, InMemoryDB::<H>::default())
		.arena
		.alloc(Shape { block, inner })
		.hash()
}

/// Sum of persist counts of wrappers whose inner child is `inner_hash`; `None` if no such
/// wrapper is a GC root. Test helper (scans all roots).
#[cfg(any(test, feature = "test-utils"))]
pub fn tagged_pin_count<D: DB>(arena: &Arena<D>, inner_hash: &ArenaHash<D::Hasher>) -> Option<u32> {
	arena.with_backend(|backend| {
		let mut total = 0u32;
		for (hash, count) in backend.get_roots() {
			let Some((_, child)) = backend.get(&hash).and_then(parse_wrapper) else {
				continue;
			};
			if &child == inner_hash {
				total = total.saturating_add(count);
			}
		}
		(total > 0).then_some(total)
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::gc::tests::FatLeaf;
	use ledger_storage_ledger_8::{DefaultHasher, Storage, db::InMemoryDB};

	type D = InMemoryDB<DefaultHasher>;

	/// The node's whole payload, via a full round trip of its serialization: the reference
	/// [`parse_wrapper`] must agree with.
	fn payload_bytes<H: WellBehavedHasher>(obj: &OnDiskObject<H>) -> Option<Vec<u8>> {
		use midnight_serialize::Deserializable;
		let mut buf = Vec::new();
		obj.serialize(&mut buf).ok()?;
		Vec::<u8>::deserialize(&mut &buf[..], 0).ok()
	}

	/// A node with an arbitrary payload and one child, for shapes close to a wrapper.
	#[derive(Clone)]
	struct Raw {
		payload: Vec<u8>,
		child: Sp<FatLeaf, D>,
	}

	impl Storable<D> for Raw {
		fn children(&self) -> Vec<ArenaKey<DefaultHasher>> {
			vec![self.child.as_child()]
		}

		fn to_binary_repr<W: Write>(&self, writer: &mut W) -> Result<(), Error> {
			writer.write_all(&self.payload)
		}

		fn from_binary_repr<R: Read>(
			_reader: &mut R,
			_child_nodes: &mut impl Iterator<Item = ArenaKey<DefaultHasher>>,
			_loader: &impl Loader<D>,
		) -> Result<Self, Error> {
			unreachable!("never loaded")
		}
	}

	fn new_arena() -> Arena<D> {
		Storage::new(64, D::default()).arena
	}

	fn leaf(arena: &Arena<D>, v: u64) -> Sp<FatLeaf, D> {
		arena.alloc(FatLeaf(v))
	}

	fn raw_root_count(arena: &Arena<D>, inner: &Sp<FatLeaf, D>) -> Option<u32> {
		arena.with_backend(|b| b.get_roots().get(&inner.hash()).copied())
	}

	#[test]
	fn persist_tagged_pins_wrapper_not_inner() {
		let arena = new_arena();
		let inner = leaf(&arena, 7);
		let _wrapper = persist_tagged(&arena, 1, &inner);

		assert_eq!(raw_root_count(&arena, &inner), None, "inner is not a raw GC root");
		assert_eq!(tagged_pin_count(&arena, &inner.hash()), Some(1));
	}

	#[test]
	fn same_tag_and_inner_share_key_and_count() {
		let arena = new_arena();
		let inner = leaf(&arena, 1);
		let w1 = persist_tagged(&arena, 1, &inner);
		let w2 = persist_tagged(&arena, 1, &inner);
		assert_eq!(w1.hash(), w2.hash());
		assert_eq!(tagged_pin_count(&arena, &inner.hash()), Some(2));
	}

	#[test]
	fn different_tag_gives_different_key() {
		let arena = new_arena();
		let inner = leaf(&arena, 1);
		let w1 = persist_tagged(&arena, 1, &inner);
		let w2 = persist_tagged(&arena, 2, &inner);
		assert_ne!(w1.hash(), w2.hash());
		assert_eq!(tagged_pin_count(&arena, &inner.hash()), Some(2));
	}

	#[test]
	fn wrapper_hash_matches_the_persisted_wrapper() {
		let arena = new_arena();
		let staged = || arena.with_backend(|b| (b.get_write_cache_len(), b.get_roots().len()));
		let fat = leaf(&arena, 9);
		let small = arena.alloc(7u64);
		assert!(matches!(small.as_child(), ArenaKey::Direct(_)), "setup: an inlined value");

		let before = staged();
		let computed_fat = wrapper_hash(3, fat.as_child());
		let computed_small = wrapper_hash(3, small.as_child());
		assert_eq!(staged(), before, "nothing is staged in the shared arena");

		assert_eq!(computed_fat, persist_tagged(&arena, 3, &fat).hash());
		assert_eq!(computed_small, persist_tagged(&arena, 3, &small).hash());
		assert_ne!(wrapper_hash(4, fat.as_child()), computed_fat, "the block number is hashed");
	}

	#[test]
	fn wrapper_payload_format_is_frozen() {
		let arena = new_arena();
		let inner = leaf(&arena, 5);
		let wrapper = persist_tagged(&arena, 0x0102_0304, &inner);

		let mut expected = b"tagged-root[v1]".to_vec();
		expected.extend_from_slice(&[0x04, 0x03, 0x02, 0x01]);

		let payload = arena.with_backend(|backend| {
			let obj = backend.get(&wrapper.hash()).expect("wrapper node present");
			assert_eq!(obj.children.len(), 1);
			assert_eq!(obj.children[0].hash(), &inner.hash());
			payload_bytes(obj).expect("payload")
		});
		assert_eq!(payload, expected);
	}

	#[test]
	fn parse_wrapper_matches_the_full_payload_on_shapes_near_a_wrapper() {
		let arena = new_arena();
		let child = leaf(&arena, 9);
		let with = |payload: Vec<u8>| -> Option<(u32, ArenaHash<DefaultHasher>)> {
			// Persisted like a real wrapper, so the node is stored even when small.
			let mut sp = arena.alloc(Raw { payload: payload.clone(), child: child.clone() });
			sp.persist();
			arena.with_backend(|backend| {
				let obj = backend.get(&sp.hash()).expect("node present");
				let reference = payload_bytes(obj).and_then(|p| {
					let block = p.strip_prefix(&MAGIC[..])?.try_into().ok()?;
					Some((u32::from_le_bytes(block), obj.children[0].hash().clone()))
				});
				let parsed = parse_wrapper(obj);
				assert_eq!(parsed, reference, "payload {payload:?}");
				parsed
			})
		};
		let wrapper = |block: u32| {
			let mut p = MAGIC.to_vec();
			p.extend_from_slice(&block.to_le_bytes());
			p
		};
		assert_eq!(with(wrapper(7)).map(|(b, _)| b), Some(7));
		assert_eq!(with(wrapper(u32::MAX)).map(|(b, _)| b), Some(u32::MAX));
		// One byte more or less, a longer payload with the wrapper as its prefix, a wrong magic,
		// an empty payload and a large one: none is a wrapper.
		let mut longer = wrapper(7);
		longer.push(0);
		assert_eq!(with(longer), None);
		assert_eq!(with(wrapper(7)[..PAYLOAD_LEN - 1].to_vec()), None);
		let mut long = wrapper(7);
		long.extend_from_slice(&[0xab; 300]);
		assert_eq!(with(long), None);
		let mut magic = wrapper(7);
		magic[0] ^= 1;
		assert_eq!(with(magic), None);
		assert_eq!(with(Vec::new()), None);
		assert_eq!(with(vec![0x13; 5000]), None);
	}
}
