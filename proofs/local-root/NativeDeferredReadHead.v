(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Provider custody is modeled separately from a FUSE reply. Only a
   confirmed successful finish or discard pays for retrying the head. *)
Inductive Completion := Pending | Interrupted | Uncertain | Retired.
Inductive Frame := Read (unique : nat) | Conflict (unique : nat).

Definition may_retry (completion : Completion) (owner_still_held : bool) :=
  match completion with Retired => owner_still_held | _ => false end.

Definition retry_head completion held admitted (frames : list Frame) :
  list Frame * option nat :=
  match frames with
  | Read u :: tail =>
      if may_retry completion held && admitted then (tail, Some u)
      else (frames, None)
  | _ => (frames, None)
  end.

Theorem unconfirmed_retirement_preserves_head completion held admitted frames :
  completion <> Retired -> retry_head completion held admitted frames = (frames, None).
Proof. intros H. destruct completion, frames as [|[|] tail]; simpl; auto; contradiction. Qed.

Theorem older_conflict_blocks_every_younger_read completion held admitted oldest tail :
  retry_head completion held admitted (Conflict oldest :: tail) = (Conflict oldest :: tail, None).
Proof. reflexivity. Qed.

Theorem refusal_does_not_consume_a_frame completion held frames :
  retry_head completion held false frames = (frames, None).
Proof. destruct frames as [|[|] tail]; simpl; now try rewrite andb_false_r. Qed.

Theorem admitted_read_is_exactly_the_oldest completion held admitted frames tail u :
  retry_head completion held admitted frames = (tail, Some u) ->
  completion = Retired /\ held = true /\ admitted = true /\ frames = Read u :: tail.
Proof.
  destruct frames as [|[v|v] rest]; simpl; try discriminate.
  destruct completion, held, admitted; simpl; try discriminate.
  intros H; inversion H; auto.
Qed.

Theorem retry_preserves_four_frame_bound completion held admitted frames :
  length frames <= 4 -> length (fst (retry_head completion held admitted frames)) <= 4.
Proof.
  destruct frames as [|[|] tail]; simpl; intros H; auto.
  destruct (may_retry completion held && admitted); simpl; lia.
Qed.

Theorem confirmed_slot_can_go_to_oldest_read u tail :
  retry_head Retired true true (Read u :: tail) = (tail, Some u).
Proof. reflexivity. Qed.

Print Assumptions unconfirmed_retirement_preserves_head.
Print Assumptions older_conflict_blocks_every_younger_read.
Print Assumptions refusal_does_not_consume_a_frame.
Print Assumptions admitted_read_is_exactly_the_oldest.
Print Assumptions retry_preserves_four_frame_bound.
Print Assumptions confirmed_slot_can_go_to_oldest_read.
