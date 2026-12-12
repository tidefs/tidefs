(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* An admitted mount exposes exactly the read-only projection of the head's
   prefix. Eligibility abstracts validation of the authenticated base anchor,
   exact entry IDs, range bounds, generations and payload checksums. *)
From Stdlib Require Import Arith Bool List.
Section SelectedPrefix.
Context {Range Byte : Type}.
Variable eligible : Range -> bool.
Variable apply : Byte -> Range -> Byte.
Definition select (head : nat) (log : list Range) :=
  let selected := firstn head log in
  if (length selected =? head) && forallb eligible selected
  then Some selected else None.
Definition mounted_read (base : Byte) (head : nat) (log : list Range) :=
  option_map (fun prefix => fold_left apply prefix base) (select head log).

Theorem mount_admits_only_checked_head head log prefix :
  select head log = Some prefix ->
  prefix = firstn head log /\ length prefix = head /\ Forall (fun r => eligible r = true) prefix.
Proof.
  unfold select. destruct (_ && _) eqn:E; [|discriminate]. intros H. inversion H; subst prefix.
  apply andb_true_iff in E as [Hlen Hok].
  split; [reflexivity|]. split; [now apply Nat.eqb_eq|].
  apply Forall_forall. exact (proj1 (forallb_forall eligible _) Hok).
Qed.

Theorem cold_read_ignores_unpublished_tail base prefix tail :
  Forall (fun r => eligible r = true) prefix ->
  mounted_read base (length prefix) (prefix ++ tail) = Some (fold_left apply prefix base).
Proof.
  intros H. unfold mounted_read, select.
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. rewrite app_nil_r, Nat.eqb_refl. simpl.
  pose proof (proj1 (Forall_forall (fun r => eligible r = true) _) H) as HP. rewrite (proj2 (forallb_forall eligible _) HP); reflexivity.
Qed.

Theorem unavailable_or_invalid_selection_is_not_a_stale_mount head log base :
  (length log < head \/ exists r, In r (firstn head log) /\ eligible r = false) ->
  mounted_read base head log = None.
Proof.
  intros H. unfold mounted_read.
  destruct (select head log) as [selected|] eqn:E; [|reflexivity].
  apply mount_admits_only_checked_head in E as [-> [Len Check]].
  destruct H as [Short|[r [Found Bad]]].
  - rewrite firstn_length, Nat.min_r in Len by now apply Nat.lt_le_incl. rewrite Len in Short; exfalso; exact (Nat.lt_irrefl _ Short).
  - rewrite ((proj1 (Forall_forall (fun r => eligible r = true) _) Check) _ Found) in Bad. discriminate.
Qed.
End SelectedPrefix.
Print Assumptions mount_admits_only_checked_head.
Print Assumptions cold_read_ignores_unpublished_tail.
Print Assumptions unavailable_or_invalid_selection_is_not_a_stale_mount.
