---
name: upstream-release
description: "Bring a public release branch (release/node-*) back into main after the release ships: triage each release commit (apply, already equivalent on main, or wrong for main), agree the triage with the human, replay in release order, archive the release's change files, then merge with -s ours so the release becomes an ancestor of main. Use for: upstream a release, merge a release back into main, forward-port release fixes."
---

# Upstream a release

`upstream` means `release/node-<version>` → `main`. (`backport` is the other direction.)
Do it once the release has shipped, so every fix in the release reaches `main` and the
release branch becomes an ancestor of `main`.

Reference run: https://github.com/midnightntwrk/midnight-node/pull/2403 (2.1.101).

## Why replay instead of merging

A plain `git merge` conflicts in hundreds of files, because both lines build the ledger,
weights and chain specs independently. Replaying each release commit onto `main` keeps
every conflict small and local. It also gives reviewers a 1:1 map from release commit to
main commit.

## Phase 1: triage (no commits yet)

1. **Branch** off `main`: `git switch -c <moniker>-merge-back-<version> origin/main`.

2. **List the commits.** A previous upstream's `-s ours` merge already made its release an
   ancestor of `main`, so this range holds only the new commits:

   ```bash
   git log --reverse --no-merges --format='%h %an %s' \
     origin/main..origin/release/node-<version>
   ```

3. **Ask two questions about each commit:**
   - **Is there an equivalent on `main` already?** Look for it in this order:
     - `git cherry -v origin/main origin/release/node-<version>`: a `-` line means a
       patch with the same content is already on main.
     - Search by PR number or subject: `git log origin/main --grep='#NNNN'`. A backport
       usually cites the PR it came from.
     - Search by code: `git log origin/main -S'<distinctive line>' -- <path>`.
     - The same bug fixed differently on `main`, or the code removed or refactored
       there. Read the main code at the affected path, not just the history.
   - **Is it correct for `main`?** It isn't if `main` has moved on in a way that makes
     it wrong or pointless. Examples:
     - version bumps (main keeps its own version);
     - CI fixes that only bring the release line's older CI up to date with main.
       A fix to the release CI process itself is not this case: classify it as `apply`,
       or as `equivalent` if main already has it;
     - release-only pins and workarounds;
     - changes to generated artefacts (see Phase 2, step 2);
     - a fix whose premise no longer holds on main (different ledger version, removed
       pallet, changed API).

4. **Classify each commit** as one of:

   | Status          | Meaning                                                  |
   | --------------- | -------------------------------------------------------- |
   | apply           | Correct for main, not there yet                          |
   | partial         | Apply only part of it; name the part you drop, and why    |
   | equivalent      | Main already has it; cite the main SHA or PR             |
   | not-for-main    | Wrong or pointless on main; give the reason              |

   Give one line of evidence per row. Write `apply` only when you have looked for an
   equivalent and found none.

5. **Get agreement. Stop here.** Show the human the triage table (release SHA, author,
   subject, status, evidence) and wait until they agree. Every `equivalent` and
   `not-for-main` row means a fix will not land on main, so the human must sign off on it.
   Change the table to match their answers before going on.

## Phase 2: replay (after agreement)

1. **Go through the agreed table in release order:**
   - **apply / partial:** run `git cherry-pick -x <sha>`. Cherry-pick keeps the original
     author, and `-x` records where the commit came from. If it conflicts, `main`'s
     structure wins and you re-apply the commit's *behaviour*. Explain the resolution, and
     any part you dropped, in a `Port note (main):` paragraph in the commit message.
   - **equivalent / not-for-main:** make an explicit empty commit, so the map from release
     to main has no gaps:

     ```text
     chore: skip release/node-<version> <short-sha> "<original subject>"

     <agreed reason, e.g. "Equivalent already on main as <main-sha> (#NNNN)">

     Release commit: <full-sha>
     Original author: <name> <email>
     ```

     Apply it with `git commit --allow-empty -F <msgfile>`.

2. **Regenerate artefacts. Never copy them from the release.** Rebuild metadata, chain
   specs, genesis and lockfiles on `main` (`/bot rebuild-metadata`, the `+rebuild-*`
   targets, `cargo update -p <crate> --precise <ver>`). The one exception is benchmark
   weights: they depend on the machine they were measured on, so port the release's
   weights verbatim in a single `feat(runtime): port the <version> benchmark weights to
   main` commit.

## Phase 3: archive the release's change files

1. Once the replay is done, `.changes_archive/node-<version>/` must hold exactly what the
   release shipped:
   - **Which files.** Take the change files that are new at tag `node-<version>`
     compared with the previous release tag (`git ls-tree -r --name-only <tag> changes/`
     at both tags). Leave out `index.md`.
   - **Where each comes from.** If a file is in `changes/` on the branch (brought over
     by an applied commit), `git mv` it into the archive. If it isn't (its commit was
     skipped), extract it from the tag: `git show <tag>:<path>`. Copy
     `changes/index.md` from the tag into the archive as well.
   - **Main's own change files for `equivalent` commits.** These describe a fix that
     has now been released. If they stay in `changes/`, the next main release announces
     the fix a second time. List them and agree with the human whether to archive them
     under this release or delete them.
   - **Commit:** `chore: archive released change files for node-<version>`. In the
     message, say which files were moved, which were extracted from the tag, and which
     were main equivalents.

## Phase 4: close the loop

1. **Record the release as merged into `main`.** The release branch forked from `main`,
   but its own commits reached `main` as cherry-picks with new SHAs, so git cannot see
   them there. This merge changes no files: it makes the release an ancestor of `main`,
   so the next upstream's `main..release` range holds only new commits (2.1.300: 44
   commits, against 127 without the 2.1.101 merge):

   ```bash
   git merge -s ours origin/release/node-<version> \
     -m 'chore: merge release/node-<version> into main (history only)'
   ```

   Run `git diff HEAD^1 HEAD` afterwards: it must print nothing.

2. **Verify.** Run `cargo clippy` and `cargo test` on the crates the replayed commits
    touched, plus `cargo metadata --locked`. Every commit from Phase 1, step 2, must
    appear exactly once among the `cherry picked from commit` / `Release commit:` trailers in
    `origin/main..HEAD`.

3. **PR.** Open it as a draft against `main`:
    - Title: `chore: merge release/node-<version> back into main`
    - Body:
      - Overview: the method and the count for each status.
      - Ledger and dependency moves.
      - The agreed triage table, collapsed, with each row's main commit filled in.
      - Blockers, such as an infrastructure change that must be applied first.
    - Merge with a **merge commit**, never squash: squashing destroys the 1:1 record.

## DCO

Cherry-picked commits keep their original authors. If some of those commits have no
`Signed-off-by`, the required DCO check goes red. A human clears it with DCO remediation
commits. An agent must not author one.

## Comment pass

Skip comment-cleanup, despite the `AGENTS.md` rule: replayed commits should match the
release where practical.
