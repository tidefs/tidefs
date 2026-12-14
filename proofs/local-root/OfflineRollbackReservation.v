(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Restore replaces the selected dataset's existing grant, but must keep
   the other selected grants. Total data capacity bounds every placement,
   irrespective of reclaimable objects, append credit, or write policy. *)
Definition admits_offline_restore (capacity other restored : nat) : bool :=
  (other + restored <=? capacity)%nat.

Theorem impossible_restore_never_opens_writer capacity other restored :
  capacity < other + restored ->
  admits_offline_restore capacity other restored = false.
Proof. apply Nat.leb_gt. Qed.

Theorem restore_may_replace_its_own_grant capacity other selected restored :
  other + selected <= capacity -> restored <= selected ->
  admits_offline_restore capacity other restored = true.
Proof. intros. apply Nat.leb_le. lia. Qed.

(* The earlier inspection can open a writer, but publication must use
   the access policy on the writer's selected catalog. *)
Definition permits_restore_selection (preflight selected_read_only : bool) :=
  if selected_read_only then false else preflight.

Theorem read_only_selected_filesystem_cannot_roll_back preflight :
  permits_restore_selection preflight true = false.
Proof. reflexivity. Qed.

(* Rollback requests a new selection, not replay of an acknowledged write.
   A growing allocation uses the current catalog's limit, with slop held
   aside. Like the ordinary delta path, pure frees remain possible. *)
Definition admits_restore_quota (quota slop usage : nat) (grows : bool) :=
  if grows then (quota =? 0) || (usage <=? quota - slop) else true.

Theorem growth_above_selected_quota_refuses_restore quota slop usage :
  quota > 0 -> quota - slop < usage ->
  admits_restore_quota quota slop usage true = false.
Proof.
  intros Positive Above. unfold admits_restore_quota.
  assert ((quota =? 0) = false) as EQ by (apply Nat.eqb_neq; lia).
  apply Nat.leb_gt in Above. now rewrite EQ, Above.
Qed.

Theorem reclaiming_restore_does_not_require_quota_headroom quota slop usage :
  admits_restore_quota quota slop usage false = true.
Proof. reflexivity. Qed.
