(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool Lia.

(* Addresses are blocks. Reads come from an exact, previously selected map.
   Replacing a boundary span removes its suffix without copying payload. *)
Definition shrink (limit : nat) (old : nat -> nat) (block : nat) : nat :=
  if block <? limit then old block else 0.

Lemma retained_prefix_exact limit old block :
  block < limit -> shrink limit old block = old block.
Proof. intro H. unfold shrink. now rewrite (proj2 (Nat.ltb_lt _ _) H). Qed.

Lemma regrown_suffix_is_zero limit old block :
  limit <= block -> shrink limit old block = 0.
Proof. intro H. unfold shrink. now rewrite (proj2 (Nat.ltb_ge _ _) H). Qed.

(* An exact Pool plan covers immutable dependencies and selection. Admission
   also withholds outstanding claims and durable file reservations. No
   on-media effect is allowed before admission. The model assumes an
   exclusive author and that the Pool implements exact placement and the
   existing ordered root selector; it does not model I/O error rollback. *)
Inductive phase := Refused | Prepared | Selected.
Definition admission credit protected maps semantic root : bool :=
  protected + maps + semantic + root <=? credit.
Definition step credit protected maps semantic root (ready selected : bool) : phase :=
  if admission credit protected maps semantic root && ready
  then if selected then Selected else Prepared
  else Refused.
Definition appended p := match p with Refused => false | _ => true end.
Definition visible p (old next : nat) :=
  match p with Selected => next | _ => old end.

Lemma unfunded_resize_does_not_append credit protected maps semantic root ready selected :
  credit < protected + maps + semantic + root ->
  appended (step credit protected maps semantic root ready selected) = false.
Proof.
  intro H. unfold step, admission. now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.

Lemma refused_plan_leaves_predecessor credit protected maps semantic root old next selected :
  visible (step credit protected maps semantic root false selected) old next = old.
Proof. unfold step. destruct (admission credit protected maps semantic root); reflexivity. Qed.

Lemma prepared_plan_leaves_predecessor credit protected maps semantic root old next ready :
  visible (step credit protected maps semantic root ready false) old next = old.
Proof. unfold step. destruct (admission credit protected maps semantic root && ready); reflexivity. Qed.

Lemma admitted_footprint_leaves_protected_bytes credit protected maps semantic root :
  admission credit protected maps semantic root = true ->
  protected <= credit - (maps + semantic + root).
Proof. unfold admission. intro H. apply Nat.leb_le in H. lia. Qed.

Print Assumptions retained_prefix_exact.
Print Assumptions regrown_suffix_is_zero.
Print Assumptions unfunded_resize_does_not_append.
Print Assumptions refused_plan_leaves_predecessor.
Print Assumptions prepared_plan_leaves_predecessor.
Print Assumptions admitted_footprint_leaves_protected_bytes.
