(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool Lia.

(* The tag is the complete non-geometric extent record, not its FIEMAP
   classification. The observation here is the recorded metadata at a byte. *)
Section Coalesce.
Context {Tag : Type}.
Definition observe (base length at_byte : nat) (tag : Tag) : option Tag :=
  if (base <=? at_byte) && (at_byte <? base + length) then Some tag else None.
Definition pair base left right at_byte (a b : Tag) :=
  match observe base left at_byte a with
  | Some t => Some t | None => observe (base + left) right at_byte b end.
Theorem merge_exact base left right (a b : Tag) :
  0 < right -> ((forall i, pair base left right i a b = observe base (left + right) i a) <-> a = b).
Proof.
  intros R. split.
  - intro H. specialize (H (base+left)). unfold pair, observe in H.
    rewrite Nat.ltb_irrefl, Nat.leb_refl in H.
    assert (L : (base <=? base+left) = true) by (apply Nat.leb_le; lia).
    assert (A : (base+left <? base+left+right) = true) by (apply Nat.ltb_lt; lia).
    assert (B : (base+left <? base+(left+right)) = true) by (apply Nat.ltb_lt; lia).
    rewrite L,A,B in H. simpl in H. now inversion H.
  - intros -> i. unfold pair, observe.
    repeat match goal with |- context [?a <=? ?b] => destruct (a <=? b) eqn:? end;
    repeat match goal with |- context [?a <? ?b] => destruct (a <? b) eqn:? end;
    simpl; try reflexivity;
    repeat match goal with H : (_ <=? _) = true |- _ => apply Nat.leb_le in H
      | H : (_ <=? _) = false |- _ => apply Nat.leb_gt in H
      | H : (_ <? _) = true |- _ => apply Nat.ltb_lt in H
      | H : (_ <? _) = false |- _ => apply Nat.ltb_ge in H end; lia.
Qed.
End Coalesce.
