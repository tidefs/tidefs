(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool Lia List.
Import ListNotations.

(* Units are 128 KiB. A selected group has eight. Byte arithmetic and
   identity checks of the implementation are not axioms about the device. *)
Definition admitted first count :=
  ((count =? 1) || (count =? 4)) && (first + count <=? 8).
Definition ordinals first count := seq first count.

Theorem admitted_window_stays_in_group : forall first count ordinal,
  admitted first count = true -> In ordinal (ordinals first count) ->
  first <= ordinal < first + count /\ ordinal < 8.
Proof.
  intros first count ordinal H Hin.
  apply andb_true_iff in H as [_ H]. apply Nat.leb_le in H.
  apply in_seq in Hin. lia.
Qed.

Theorem single_request_selects_only_its_unit : forall first,
  ordinals first 1 = [first].
Proof. reflexivity. Qed.

Definition may_reply first count sealed receipt prefix current verified :=
  (admitted first count && sealed && receipt && prefix && current) &&
  forallb verified (ordinals first count).

Theorem a_failed_selected_unit_refuses_the_whole_reply : forall first count
    sealed receipt prefix current verified ordinal,
  In ordinal (ordinals first count) -> verified ordinal = false ->
  may_reply first count sealed receipt prefix current verified = false.
Proof.
  intros first count sealed receipt prefix current verified ordinal H E.
  destruct (may_reply first count sealed receipt prefix current verified) eqn:S; auto.
  apply andb_true_iff in S as [_ S]. apply forallb_forall with (x:=ordinal) in S; congruence.
Qed.

Print Assumptions admitted_window_stays_in_group.
Print Assumptions single_request_selects_only_its_unit.
Print Assumptions a_failed_selected_unit_refuses_the_whole_reply.
