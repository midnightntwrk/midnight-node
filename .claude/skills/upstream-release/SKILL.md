---
name: upstream-release
description: "Bring a public release branch (release/node-*) back into main after the release ships: triage each release commit (apply, already equivalent on main, or wrong for main), agree the triage with the human, replay in release order, archive the release's change files, then merge with -s ours so the release becomes an ancestor of main, and carry it into any newer release branch. Use for: upstream a release, merge a release back into main, forward-port release fixes."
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
     - Search by subject: `git log origin/main -i --grep='<distinctive words>'`. A
       backport gets its own PR number, so the release subject's `#NNNN` is often not
       the number on `main` (2.1.300: #2450 on the release is #2451 on `main`).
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

   Judge a commit by what it contributes to the release's final state, not hunk by hunk.
   These are not dropped parts, so the commit stays `apply`:
   - a hunk a later release commit undoes, such as a temporary git pin that a later
     commit swaps for the published crate. Replaying the series in order reproduces the
     end state;
   - a hunk where `main` already has a broader version of the same change. Keeping
     `main`'s is a conflict resolution: note it in the port note.
   - a change file. Change files replay with their commit, including in a `partial`
     commit, and a commit that only touches change files (adding a PR link, say) is
     `apply`. Phase 3 then archives them, so `main` carries the release's notes as
     released.

   `partial` is for a part that is wrong for `main` (it would move `main` backwards, such
   as a dependency below `main`'s version) or that cannot be replayed as it stands. Fold
   a commit into a later one when replaying it alone would add non-public references
   (private repo URLs) to new commits on `main`, or leave commits that do not build
   outside the org. Mark it `partial` and name the commit it folds into.

5. **Get agreement. Stop here.** Show the human the triage table (release SHA, author,
   subject, status, evidence) and wait until they agree. Every `equivalent` and
   `not-for-main` row means a fix will not land on main, so the human must sign off on it.
   Change the table to match their answers before going on.

   Present the table as a page the human can click through (an artifact, where you can
   publish one), not as a file. Link every release commit, every main commit and every
   PR, and put the open decisions at the top.

   Run the checks in Signatures and DCO now, and put any commit that needs another
   author's remediation in front of the human, so that request goes out early.

## Phase 2: replay (after agreement)

1. **Go through the agreed table in release order:**
   - **apply / partial:** run `git cherry-pick -x <sha>`. Cherry-pick keeps the original
     author, and `-x` records where the commit came from. If it conflicts, `main`'s
     structure wins and you re-apply the commit's *behaviour*. Explain the resolution, and
     any part you dropped, in a `Port note (main):` paragraph in the commit message.
     If the original subject or body names a private repo (a merge of a private fork's
     PR, say), use the conventional subject from its body instead. The original stays
     reachable through the `-x` line and the `-s ours` merge.
   - **folded:** replay the commit and the one it folds into as a single commit at the
     later commit's position. Keep both `(cherry picked from commit <sha>)` lines, so each
     release commit still appears once in the trailers.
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
   targets, `cargo update`). Lockfile rules:
   - Set the version in `Cargo.toml`, then run `cargo update -p <crate>@<old>`
     without `--precise`. With `--precise`, cargo re-resolves unrelated dependency
     edges on `main`'s lock. Check the lock diff touches only the crates you meant.
   - Don't replay a temporary git pin for a crate that has since been published.
     Take the crates.io release instead: `main` may already patch the same crate
     name (for the next ledger), and a second patch for that name does not apply.
   - The repo's 7-day `global-min-publish-age` also refuses our own just-published
     crates. Override it for that one command only:
     `cargo update --config 'registry.global-min-publish-age="1 day"' -p <crate>@<old>`.

   Two artefacts are exceptions to "never copy":
   - Benchmark weights depend on the machine they were measured on, so port the
     release's weights verbatim in a single `feat(runtime): port the <version>
     benchmark weights to main` commit.
   - Released metadata snapshots (`midnight_metadata_<version>.scale`) describe a
     runtime that has already shipped to a network, and `main` cannot rebuild it. Copy
     each from the release tag (`git show <tag>:<path>`) so `main`'s toolkit can decode
     blocks from that runtime.

3. **Regenerate `main`'s metadata once, at the end of the replay.** Expect to need it:
   the release's fixes often change pallet storage, extrinsics or runtime APIs (a
   runtime API version bump, say), and `main`'s current metadata predates them. Skip the
   release's own `rebuild metadata` commits (`not-for-main`), and make one commit after
   the last replayed commit: `earthly -P +rebuild-metadata`, or `/bot rebuild-metadata`
   once the PR is open. Do it again after every merge of `main` into the branch that
   changes the runtime. The `Metadata Check` CI job fails if it is stale.

## Phase 3: archive the release's change files

1. Once the replay is done, `.changes_archive/node-<version>/` must hold exactly what the
   release shipped:
   - **Which files.** Take the change files that are new at tag `node-<version>`
     compared with the previous release tag (`git ls-tree -r --name-only <tag> changes/`
     at both tags). Leave out `index.md`.
   - **Where each comes from.** If a file is in `changes/` on the branch (brought over
     by an applied commit), `git mv` it into the archive. If it isn't (its commit was
     skipped), extract it from the tag: `git show <tag>:<path>`. Either way the
     archived text is the tag's, even where `main` has since edited the file. Copy
     `changes/index.md` from the tag into the archive as well. Archive only after the
     last replayed commit, because late release commits often edit change files.
   - **Keep them verbatim.** Released files can fail a linter that `main` runs today.
     Don't edit them to pass it. Skip the hook for this one commit and say why in the
     message.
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
    touched, plus `cargo metadata --locked`. Check the metadata regenerated in Phase 2,
    step 3, is still current. Every commit from Phase 1, step 2, must
    appear exactly once among the `cherry picked from commit` / `Release commit:` trailers in
    `origin/main..HEAD`.

3. **PR.** Open it as a draft against `main`:
    - Title: `chore: merge release/node-<version> back into main`
    - Body:
      - Overview: the method and the count for each status.
      - Ledger and dependency moves.
      - The agreed triage table, collapsed, with each row's main commit filled in.
      - Blockers: the repo-settings PR below, and any open signature or DCO item (see
        Signatures and DCO).
    - Add a change file, `changes/node/changed/merge-back-<version>.md`, that ends
      with `PR: <this PR's URL>`. The `check-changes` job fails without one.
    - Merge with a **merge commit**, never squash: squashing destroys the 1:1 record
      and drops the `-s ours` merge, and undoing it means rewriting `main`. Open the
      body with a GitHub `> [!CAUTION]` alert headed "DO NOT SQUASH-MERGE THIS PR"
      that gives the `gh pr merge <n> --merge` command and the reason, and add the
      `status:blocked` label until the blockers clear. A line inside the overview is
      too easy to miss.

## Phase 5: merge (needs two repo-settings PRs)

The `main` ruleset requires linear history and merges through a squash-only merge
queue, so as it stands this PR cannot be merged with a merge commit. The repo setting
already allows merge commits; the ruleset is what blocks them. The ruleset is managed as
code in the org's infrastructure repo, so change it there, never in the GitHub UI:

1. **Settings off.** Once this PR is approved and green, open a PR against the
   `midnight-node` ruleset in the infrastructure repo:
   - set `required_linear_history = false`;
   - remove the `merge_queue` block.

   Merge that PR and apply it before merging this one.
2. **Merge** this PR with a merge commit (`gh pr merge <n> --merge`).
3. **Settings back on.** Straight after the merge, open a `git revert` of the PR from
   step 1 and land it. Until it lands, other PRs merge without the queue, so tell the
   team when the queue goes off and when it comes back. In 2.1.101 the queue was off for
   18 hours. Aim for less.

## Phase 6: carry the release into newer release branches

A release branch cut from `main` before this PR merged (2.1.300: `release/node-3.0.0`)
lacks the release's fixes. It needs its own PR, which is a backport (`main` →
`release/*`):

1. Branch from the newer release branch. Run `git cherry-pick -x` on each replayed
   commit of the merged PR in order (`git log --first-parent --reverse` over its range).
   Leave out the skip commits, the DCO remediation commits, the metadata rebuild,
   the `-s ours` merge and merges of `main`.
2. Rebuild metadata on this branch, and run `cargo clippy` and `cargo metadata --locked`.
3. Run `git merge -s ours origin/release/node-<version>`, so the old release becomes an
   ancestor of the newer one too. `git diff HEAD^1 HEAD` must print nothing.
4. Add this PR's link as a second `PR:` line in the merge-back change file. The
   `check-changes` job looks for a change file containing `pull/<this PR>`.
5. Open a draft PR against the newer release branch, with the same "DO NOT
   SQUASH-MERGE" alert. `release-protection` has no merge queue and no linear-history
   rule, and does not require `DCO`, so no settings PR is needed. Merge with
   `gh pr merge <n> --merge`.

Reference run: https://github.com/midnightntwrk/midnight-node/pull/2642 (2.1.300 into
3.0.0).

## Signatures and DCO

`main`'s ruleset requires signed commits and a green `DCO` check, and both look at every
commit the PR brings in. That is every commit twice: the replayed copy, plus the
release original that the `-s ours` merge carries along with its SHA unchanged.

Run these checks during Phase 1 and list the problems in the triage page. A fix that
needs someone else takes days, so ask early.

1. **Signatures.** Find every release original that is not Verified:

   ```bash
   gh api "repos/{owner}/{repo}/compare/main...release/node-<version>?per_page=100" \
     --paginate --jq '.commits[] | select(.commit.verification.verified | not) | .sha'
   ```

   Replayed copies are new commits, signed by whoever commits them, so they pass. An
   unsigned original cannot be fixed without rewriting the release branch, which is not
   allowed. Raise it with the human: the choices are an admin bypass at merge or
   leaving out the `-s ours` merge.

2. **DCO.** The app passes a commit whose `Signed-off-by` matches its author or its
   committer. It skips merge commits and GitHub `Bot`-type accounts (`renovate[bot]`,
   `github-actions[bot]`). `giles-bot` is a `User` account, so it is checked. List the
   release commits that have no sign-off and no remediation line in the range:

   ```bash
   git log --no-merges --format='%H %an%x09%s' \
     origin/main..origin/release/node-<version> --invert-grep --grep='^Signed-off-by:'
   ```

   Compare the result with the `hereby add my Signed-off-by to this commit: <sha>` lines
   in the range. Commits that are edited in the web UI often lack a sign-off. Each
   unremediated commit fails twice: once as the original and once as its copy (if it
   is replayed).

3. **Remediation.** `.github/dco.yml` on the default branch decides who can
   remediate. `main` has `thirdParty: true` (since
   https://github.com/midnightntwrk/midnight-node/pull/2636), so the human can certify
   anyone's commit:
   - Your own or `giles-bot`'s commits: the human appends one empty remediation commit,
     with a line for each SHA. Use the `dco` skill for the wording. An agent never
     authors one, and never adds `--signoff`.
   - Someone else's commit: the human either asks that author to push the remediation
     (listing both the original SHA and the copy's SHA), or adds a third-party line
     (`On behalf of <author>, I, <me>, hereby add my Signed-off-by to this commit:
     <sha>`) to the same remediation commit. A copy's SHA changes if the replay is
     redone, so remediate once the branch is final.
   - If `dco.yml` is back to `thirdParty: false`, only the author can certify their
     commit. Raise any author who cannot be reached with the human.

   One remediation commit covers the whole PR. Push it last, just before the merge.
   An admin can also mark `DCO` as passed in the PR's checks UI, but the override
   lasts only until the next push.

The release's own DCO remediation commits are `not-for-main`. Each one certifies
release SHAs by name, and the replayed copies have new SHAs, so replaying it certifies
nothing on `main`. The originals and their remediations reach the PR anyway through
the `-s ours` merge, where the SHAs still match.

## Comment pass

Skip comment-cleanup, despite the `AGENTS.md` rule: replayed commits should match the
release where practical.
