(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat.
Import ListNotations.

(* The private file can receive records before the root count is known.
   Backfilling the count observes exactly the successfully written prefix. *)
Fixpoint count_written {A : Type} (records : list A) (count : nat) : nat :=
  match records with [] => count | _ :: tail => count_written tail (S count) end.

Theorem backfilled_count_matches_records {A : Type} (records : list A) count :
  count_written records count = length records + count.
Proof.
  revert count. induction records as [|record tail IH]; intro count; simpl.
  - reflexivity.
  - rewrite IH, <- Nat.add_succ_r. reflexivity.
Qed.

Definition may_publish (complete released synced vacant : bool) :=
  andb complete (andb released (andb synced vacant)).

Theorem publish_requires_completed_stage complete released synced vacant :
  may_publish complete released synced vacant = true ->
  complete = true /\ released = true /\ synced = true /\ vacant = true.
Proof. destruct complete, released, synced, vacant; cbn; intuition discriminate. Qed.
