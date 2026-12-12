(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.
Require Import ClusteredVolumeGeometry.

(* The attempted snapshot selects a fresh catalog entry and replaces the
   source root to advance its snapshot generation. A local command cannot
   advance committed voter history. Roots model exact identity, not hashing.
   The frontier counts staged dependencies, including unselected orphans. *)
Record state := SnapshotState {
  source : selected;
  snapshot_selected : bool
}.

Definition candidate (s : state) : selected :=
  let old := source s in
  Pick (capacity old) (S (root old)) (history old) (frontier old + 2) (journal old).

(* Coupled and split append both enter after the same authority check.
   On allowed paths, staging alone does not publish an entry or a root. *)
Definition capture (old : state) (staged published : bool) : state :=
  if valid_local_successor (source old) (candidate old) && staged then
    if published then SnapshotState (candidate old) true
    else
      let s := source old in
      SnapshotState (Pick (capacity s) (root s) (history s)
        (frontier (candidate old)) (journal s)) (snapshot_selected old)
  else old.

Theorem enrolled_snapshot_refusal_is_exact old j staged published :
  journal (source old) = Some j -> capture old staged published = old.
Proof.
  intro J. unfold capture, valid_local_successor, candidate; simpl.
  assert (F : (root (source old) =? S (root (source old))) = false)
    by (apply Nat.eqb_neq; lia).
  now rewrite J, Nat.eqb_refl, F.
Qed.

Theorem unbound_capture_selects_fresh_root_and_entry old :
  journal (source old) = None ->
  capture old true true = SnapshotState (candidate old) true.
Proof. intro J. unfold capture, valid_local_successor. now rewrite J. Qed.

Theorem staged_without_publication_keeps_selected_roots old staged :
  root (source (capture old staged false)) = root (source old) /\
  history (source (capture old staged false)) = history (source old) /\
  snapshot_selected (capture old staged false) = snapshot_selected old.
Proof.
  unfold capture. destruct (valid_local_successor (source old) (candidate old) && staged);
    repeat split.
Qed.

Print Assumptions enrolled_snapshot_refusal_is_exact.
Print Assumptions unbound_capture_selects_fresh_root_and_entry.
Print Assumptions staged_without_publication_keeps_selected_roots.
