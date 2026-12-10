(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive handoff := InFlight | Stable | Lost.

Record ticket := {
  owner : nat;
  epoch : nat;
  first : nat
}.

Definition matches (a b : ticket) :=
  (owner a =? owner b) && (epoch a =? epoch b) && (first a =? first b).

Definition retire (current verified : ticket) (result : handoff) : option nat :=
  match result with
  | Stable => if matches current verified then Some (first current + 2) else None
  | _ => None
  end.

Theorem no_inflight_or_lost_retirement current verified result next :
  retire current verified result = Some next -> result = Stable.
Proof. destruct result; cbn; try discriminate. auto. Qed.

Theorem retirement_rechecks_exact_frontier current verified result next :
  retire current verified result = Some next ->
  owner current = owner verified /\ epoch current = epoch verified /\
  first current = first verified /\ next = first current + 2.
Proof.
  destruct result; cbn; try discriminate.
  unfold matches.
  destruct (((owner current =? owner verified) && (epoch current =? epoch verified)) &&
            (first current =? first verified)) eqn:E; try discriminate.
  apply andb_true_iff in E as [E Sf].
  apply andb_true_iff in E as [Ow Ep].
  apply Nat.eqb_eq in Ow, Ep, Sf.
  intros H. inversion H. auto.
Qed.
Print Assumptions retirement_rechecks_exact_frontier.

(* The small parent and its receipt extend the same ticket. Recovery may
   find those records, but they are not the authenticated file selection. *)
Definition appended_records (with_parent : bool) := if with_parent then 4 else 2.

Definition retire_bundle current verified result with_parent :=
  match retire current verified result with
  | Some _ => Some (first current + appended_records with_parent)
  | None => None
  end.

Theorem complete_parent_bundle_needs_the_same_stable_frontier current verified result next :
  retire_bundle current verified result true = Some next ->
  result = Stable /\ owner current = owner verified /\ epoch current = epoch verified /\
  first current = first verified /\ next = first current + 4.
Proof.
  unfold retire_bundle. destruct (retire current verified result) eqn:E; try discriminate.
  intros H. inversion H.
  pose proof (no_inflight_or_lost_retirement current verified result n E).
  apply retirement_rechecks_exact_frontier in E. tauto.
Qed.

Definition recover_file (old new : nat) (selected parent_checked : bool) :=
  if selected then (if parent_checked then Some new else None) else Some old.

Theorem unselected_parent_never_changes_file old new checked :
  recover_file old new false checked = Some old.
Proof. reflexivity. Qed.
Print Assumptions complete_parent_bundle_needs_the_same_stable_frontier.

(* Adapter transitions for an ordinary write-through reply. A stable
   append is not yet a filesystem write, and neither is a cache update. *)
Inductive write_reply := WaitWrite | RefuseWrite | AckWrite.
Definition reply_write_through (handle_current accepted projected : bool) :=
  if handle_current then
    if accepted && projected then AckWrite else WaitWrite
  else RefuseWrite.

Theorem write_through_ack_requires_current_accepted_and_projected h a p :
  reply_write_through h a p = AckWrite -> h = true /\ a = true /\ p = true.
Proof. destruct h, a, p; cbn; try discriminate; auto. Qed.
Print Assumptions write_through_ack_requires_current_accepted_and_projected.
