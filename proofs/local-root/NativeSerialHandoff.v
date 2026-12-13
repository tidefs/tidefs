(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The shared wire checker supplies ranges in physical append order. The
   model takes framed records, not arbitrary disk bytes. The serial epoch
   stays zero when the span descriptor generation changes. *)
Record frame := {
  lo : nat; hi : nat; birth : nat; epoch : nat; framed : bool
}.

Fixpoint through pos next last (records : list frame) : option nat :=
  match records with
  | [] => if Nat.eqb pos last then Some next else None
  | r :: rs =>
      if Nat.eqb (lo r) pos && Nat.ltb pos (hi r) && Nat.leb (hi r) last &&
         Nat.eqb (birth r) next && Nat.eqb (epoch r) 0 && framed r
      then through (hi r) (S next) last rs else None
  end.

Theorem complete_run_counts_births records pos next last output :
  through pos next last records = Some output -> output = next + length records.
Proof.
  revert pos next. induction records as [|r rs IH]; intros pos next H; simpl in H.
  - destruct (Nat.eqb pos last); inversion H; simpl; lia.
  - destruct (_ && framed r); [|discriminate]. apply IH in H. simpl; lia.
Qed.

Theorem incomplete_sealed_run_refuses pos next last :
  pos <> last -> through pos next last [] = None.
Proof. intro H. simpl. apply Nat.eqb_neq in H. now rewrite H. Qed.

Theorem invalid_frame_refuses pos next last r rs :
  lo r <> pos \/ hi r <= pos \/ last < hi r \/ birth r <> next \/
  epoch r <> 0 \/ framed r = false -> through pos next last (r :: rs) = None.
Proof.
  simpl. intros [A | [B | [C | [D | [E | F]]]]].
  - apply Nat.eqb_neq in A. now rewrite A.
  - apply Nat.ltb_ge in B. now rewrite B, andb_false_r.
  - assert (Nat.leb (hi r) last = false) as X by now apply Nat.leb_gt.
    now rewrite X, andb_false_r.
  - apply Nat.eqb_neq in D. now rewrite D, andb_false_r.
  - apply Nat.eqb_neq in E. now rewrite E, andb_false_r.
  - now rewrite F, andb_false_r.
Qed.

Record run := { start : nat; stop : nat; frames : list frame }.
Fixpoint replay next spans : option nat :=
  match spans with
  | [] => Some next
  | t :: ts =>
      match through (start t) next (stop t) (frames t) with
      | Some advanced => replay advanced ts
      | None => None
      end
  end.

Theorem replay_bounded_with_one_global_record_budget next spans output bound :
  replay next spans = Some output ->
  fold_right (fun r n => length (frames r) + n) 0 spans <= bound ->
  output <= next + bound.
Proof.
  assert (forall next spans output, replay next spans = Some output ->
    output = next + fold_right (fun r n => length (frames r) + n) 0 spans) as Exact.
  { intros n rs. revert n. induction rs as [|r rest IH]; intros n last H; simpl in *.
    - inversion H; lia.
    - destruct (through (start r) n (stop r) (frames r)) as [m|] eqn:Step;
        [|discriminate]. apply complete_run_counts_births in Step. apply IH in H. lia. }
  intros H B. apply Exact in H. lia.
Qed.

Theorem later_range_cannot_skip_a_bad_sealed_run first rest next :
  through (start first) next (stop first) (frames first) = None ->
  replay next (first :: rest) = None.
Proof. simpl. intros H. now rewrite H. Qed.

(* Protect the entire predecessor prefix, including all inter-span gaps,
   descriptors, tombstones, history, and the known zero header at the end.
   This is independent of which records appear in the final inventory. *)
Definition contains a b x := a <= x < b.
Theorem staging_after_zero_header_cannot_touch_old_prefix
    data last header address bytes x :
  last + header <= address -> contains data (last + header) x ->
  ~ contains address (address + bytes) x.
Proof. unfold contains. lia. Qed.

(* A conversion retains the exact view and next birth. The observations
   below come from the normal Pool receipt and the checked inventory
   successor; the model does not prove that the bytes supply them. *)
Record frontier := { receipt : nat; root : nat; next_birth : nat }.
Inductive publication := Before | FirstCopy | BothCopies.
Definition readable (before after : frontier) stage :=
  match stage with Before => before | FirstCopy | BothCopies => after end.
Definition writable stage :=
  match stage with BothCopies => true | _ => false end.

Theorem conversion_preserves_view_and_never_credits_a_split
    before after stage :
  receipt before = receipt after -> root before = root after ->
  next_birth before = next_birth after ->
  readable before after stage = before /\
  (writable stage = true -> stage = BothCopies).
Proof.
  destruct before, after, stage; simpl; intros A B C; subst; split;
    try reflexivity; try discriminate.
Qed.

Print Assumptions complete_run_counts_births.
Print Assumptions incomplete_sealed_run_refuses.
Print Assumptions invalid_frame_refuses.
Print Assumptions replay_bounded_with_one_global_record_budget.
Print Assumptions later_range_cannot_skip_a_bad_sealed_run.
Print Assumptions staging_after_zero_header_cannot_touch_old_prefix.
Print Assumptions conversion_preserves_view_and_never_credits_a_split.
