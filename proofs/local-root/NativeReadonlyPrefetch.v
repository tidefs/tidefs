(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The restricted member owner and the ordinary checked read are unchanged.
   Linux may honor, ignore or fail the hint. A hint conveys no selected data. *)
Definition body_hint (page_min limit member start expected selected : nat)
    (plain : bool) : option (nat * nat) :=
  if plain && (expected =? selected) && (0 <? expected) &&
     (page_min <=? expected) && (expected <=? limit) &&
     (start + expected <=? member)
  then Some (start, expected) else None.

Theorem native_body_hint_is_selected_and_bounded minimum limit member start expected selected plain off len :
  body_hint minimum limit member start expected selected plain = Some (off, len) ->
  plain = true /\ len = selected /\ off = start /\
  0 < len /\ minimum <= len <= limit /\ off + len <= member.
Proof.
  unfold body_hint. destruct (plain && _ && _ && _ && _ && _) eqn:E;
    intro H; try discriminate. inversion H; subst off len.
  repeat rewrite Bool.andb_true_iff in E.
  destruct E as [[[[[P Q] A] B] C] D].
  apply Nat.eqb_eq in Q. apply Nat.ltb_lt in A.
  apply Nat.leb_le in B. apply Nat.leb_le in C. apply Nat.leb_le in D.
  subst expected. tauto.
Qed.

Definition admit {Selected Error : Type} (check : Error + Selected)
    (_hint : option bool) : Error + Selected := check.

Theorem native_prefetch_does_not_replace_checked_read {Selected Error}
    (check : Error + Selected) result : admit check result = admit check None.
Proof. reflexivity. Qed.

Print Assumptions native_body_hint_is_selected_and_bounded.
Print Assumptions native_prefetch_does_not_replace_checked_read.
