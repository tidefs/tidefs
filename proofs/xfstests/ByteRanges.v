(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool List Lia.
Require Import SparseTruncate.
Local Open Scope bool_scope.

(* Logical file bytes only. Linux and the filesystem decide actual admission;
   these preconditions delimit the two pinned successful operation schedules. *)
Definition contains off len i := (off <=? i) && (i <? off + len).
Definition paint off len b size f :=
  File size (fun i => if contains off len i then b else cell f i).
Definition write_run off len b f :=
  if len =? 0 then f else paint off len b (Nat.max (eof f) (off + len)) f.
Definition zero_keep off len f := paint off len 0 (eof f) f.
Definition collapsed off len f :=
  File (eof f - len) (fun i => cell f (if i <? off then i else i + len)).

Theorem zero_keep_reads off len f i :
  read (zero_keep off len f) i =
  if contains off len i then option_map (fun _ => 0) (read f i) else read f i.
Proof. unfold read, zero_keep, paint, cell; cbn [contents eof]. now destruct (i <? eof f), (contains off len i). Qed.

(* Alternating or repeated zero ranges affect the union, even with holes,
   overlapping ranges, or a request partly beyond EOF. *)
Definition zero_all (ranges : list (nat * nat)) f := fold_left (fun f r => zero_keep (fst r) (snd r) f) ranges f.
Theorem zero_all_reads ranges f i :
  read (zero_all ranges f) i =
  if existsb (fun r => contains (fst r) (snd r) i) ranges
  then option_map (fun _ => 0) (read f i) else read f i.
Proof.
  revert f; induction ranges as [|[off len] rest IH]; intro f.
  - reflexivity.
  - cbn [zero_all fold_left fst snd].
    fold (zero_all rest (zero_keep off len f)).
    rewrite IH, zero_keep_reads. cbn [existsb fst snd].
    destruct (contains off len i), (existsb _ rest), (read f i); reflexivity.
Qed.

Theorem collapse_reads off len f i : off + len <= eof f ->
  read (collapsed off len f) i = read f (if i <? off then i else i + len).
Proof.
  intro H. unfold read, collapsed, cell; cbn [contents eof].
  destruct (Nat.ltb_spec i off) as [P|P].
  - rewrite (proj2 (Nat.ltb_lt (i) (eof f - len)) ltac:(lia)).
    rewrite (proj2 (Nat.ltb_lt (i) (eof f)) ltac:(lia)).
    reflexivity.
  - destruct (Nat.ltb_spec i (eof f - len)).
    + rewrite (proj2 (Nat.ltb_lt (i + len) (eof f)) ltac:(lia)).
      reflexivity.
    + rewrite (proj2 (Nat.ltb_ge (i + len) (eof f)) ltac:(lia)).
      reflexivity.
Qed.

Theorem write_run_reads off len b f i : 0 < len ->
  read (write_run off len b f) i =
  if contains off len i then Some b
  else if i <? Nat.max (eof f) (off + len) then Some (cell f i) else None.
Proof.
  intro H. unfold write_run; rewrite (proj2 (Nat.eqb_neq len 0) ltac:(lia)).
  unfold read, paint; cbn [contents eof]. destruct (contains off len i) eqn:C; [|now destruct (_ <? _)].
  unfold contains in C. apply andb_true_iff in C as [_ U]. apply Nat.ltb_lt in U.
  rewrite (proj2 (Nat.ltb_lt i (Nat.max (eof f) (off + len))) ltac:(lia)). reflexivity.
Qed.

Inductive operation := WriteRun (off len byte : nat) | Collapse (off len : nat)
  | ZeroKeep (off len : nat).

Definition step f op : bool * file :=
  match op with
  | WriteRun off len b => (true, write_run off len b f)
  | Collapse off len =>
      if (0 <? len) && (off + len <? eof f) then (true, collapsed off len f)
      else (false, f)
  | ZeroKeep off len =>
      if 0 <? len then (true, zero_keep off len f) else (false, f)
  end.

Theorem refused_step_preserves f op next : step f op = (false, next) -> next = f.
Proof.
  destruct op; cbn [step]; try discriminate.
  - destruct ((0 <? len) && (off + len <? eof f)); congruence.
  - destruct (0 <? len); congruence.
Qed.

Theorem keep_size_does_not_move_eof off len f :
  eof (snd (step f (ZeroKeep off len))) = eof f.
Proof. cbn [step]. now destruct (0 <? len). Qed.

Fixpoint run f ops :=
  match ops with
  | nil => Some f
  | op :: rest => let '(ok, next) := step f op in if ok then run next rest else None
  end.
Definition expected := run empty.
