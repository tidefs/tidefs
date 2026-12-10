(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Credit already excludes receipts and the generation extension. Only the
   frame debits reduce it in this step. This models the ordinary plain
   singleton plan, not transformed records, member I/O or allocation. *)
Fixpoint bytes (frames : list nat) : nat :=
  match frames with [] => 0 | n :: rest => n + bytes rest end.

Fixpoint debit (credit : nat) (frames : list nat) : option nat :=
  match frames with
  | [] => Some credit
  | n :: rest => if n <=? credit then debit (credit - n) rest else None
  end.

Lemma debit_exact frames : forall initial remaining,
  debit initial frames = Some remaining -> bytes frames + remaining = initial.
Proof.
  induction frames as [| n rest IH]; simpl; intros initial remaining H.
  - inversion H. reflexivity.
  - destruct (n <=? initial) eqn:Bound; try discriminate.
    apply Nat.leb_le in Bound. specialize (IH _ _ H). lia.
Qed.

Theorem reservation_matches_frames_tail frames initial remaining receipts tail :
  debit initial frames = Some remaining ->
  initial - remaining + receipts + tail = bytes frames + receipts + tail.
Proof. intro H. apply debit_exact in H. lia. Qed.

(* Physical identity and progress belong to the existing append, not to the
   optional allocation. These are the only observations made by the model. *)
Record BeforeAppend := Before { capacity : nat; frontier : nat; generation : nat }.
Definition reserve (allocated : option nat) (state : BeforeAppend) :=
  match allocated with
  | None => state
  | Some capacity' => Before capacity' (frontier state) (generation state)
  end.

Theorem reservation_preserves_write_authority result state :
  frontier (reserve result state) = frontier state /\
  generation (reserve result state) = generation state.
Proof. destruct result; simpl; auto. Qed.

Theorem reservation_miss_leaves_existing_path state : reserve None state = state.
Proof. reflexivity. Qed.

Print Assumptions reservation_matches_frames_tail.
Print Assumptions reservation_preserves_write_authority.
Print Assumptions reservation_miss_leaves_existing_path.
