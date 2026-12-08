(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import SparseTruncate ByteRanges.
Local Open Scope bool_scope.

(* generic/072: sizes in KiB, one initially empty file. Worker calls can
   interleave between the 100 KiB truncate and the collapse. In particular
   several collapses can succeed without an intervening truncate. *)
Inductive call := Grow | Clear | Collapse16.
Inductive receipt := Done | Unsupported | InvalidRange.
Definition outcome supported op size :=
  match op with
  | Grow => (Done, 100)
  | Clear => (Done, 0)
  | Collapse16 =>
      if supported : bool then
        if 16 <? size then (Done, size - 16) else (InvalidRange, size)
      else (Unsupported, size)
  end.
Definition apply_call supported f op :=
  match op with
  | Grow => resize true 100 f
  | Clear => resize true 0 f
  | Collapse16 => match fst (outcome supported op (eof f)) with
      | Done => collapsed 0 16 f | _ => f end
  end.

Theorem same_eof supported f op :
  eof (apply_call supported f op) = snd (outcome supported op (eof f)).
Proof.
  destruct op; simpl; try reflexivity.
  now destruct supported, (16 <? eof f).
Qed.

Theorem refusal_unchanged supported f op :
  fst (outcome supported op (eof f)) <> Done -> apply_call supported f op = f.
Proof. destruct op; simpl; try congruence. now destruct supported, (16 <? eof f). Qed.

Definition valid_size supported n :=
  n = 0 \/ exists k, n = 100 - 16 * k /\ k <= 6 /\ (supported = false -> k = 0).

Lemma valid_step supported size op :
  valid_size supported size -> valid_size supported (snd (outcome supported op size)).
Proof.
  unfold valid_size. destruct op.
  - intros _. right. exists 0. repeat split; lia.
  - intros _. now left.
  - cbn [outcome]. destruct supported; [|tauto].
    intros [->|[k [-> [A _]]]]; [now left|].
    destruct (16 <? 100 - 16 * k) eqn:E; cbn [snd].
    + apply Nat.ltb_lt in E. right. exists (S k). split; [lia|]. split; [lia|discriminate].
    + right. exists k. repeat split; auto; discriminate.
Qed.

Definition zero_file f := forall i, cell f i = 0.
Lemma zero_step supported f op : zero_file f -> zero_file (apply_call supported f op).
Proof.
  intros Z i; destruct op.
  - now apply untouched_resize, Z.
  - now apply untouched_resize, Z.
  - cbn [apply_call outcome]. destruct supported, (16 <? eof f); try apply Z.
    change ((if i <? eof f - 16 then cell f (i + 16) else 0) = 0). destruct (i <? eof f - 16); [apply Z|reflexivity].
Qed.

Theorem finite_interleaving supported ops :
  let after := fold_left (apply_call supported) ops empty in
  valid_size supported (eof after) /\ zero_file after.
Proof.
  assert (Inv : forall f, valid_size supported (eof f) /\ zero_file f ->
       valid_size supported (eof (fold_left (apply_call supported) ops f)) /\
       zero_file (fold_left (apply_call supported) ops f)).
  { induction ops as [|op ops IH]; intros f [A B]; cbn [fold_left]; [auto|].
    apply IH; split; [rewrite same_eof; now apply valid_step|now apply zero_step]. }
  apply Inv; split; [now left|]. intro i. unfold empty, cell. now destruct i.
Qed.

Theorem interleaving_image supported ops i :
  let after := fold_left (apply_call supported) ops empty in
  read after i = if i <? eof after then Some 0 else None.
Proof.
  cbn zeta. destruct (finite_interleaving supported ops) as [_ Z].
  specialize (Z i). unfold read, cell in *.
  now destruct (i <? eof (fold_left (apply_call supported) ops empty)); rewrite ?Z.
Qed.

Definition accepts_size supported kib :=
  (kib =? 0) || existsb (fun k => kib =? 100 - 16 * k)
    (seq 0 (if supported : bool then 7 else 1)).
Theorem accepts_size_exact supported kib : accepts_size supported kib = true <-> valid_size supported kib.
Proof.
  unfold accepts_size, valid_size. rewrite orb_true_iff, Nat.eqb_eq, existsb_exists.
  split; intros [Z | [k [A B]]]; [auto| |auto|]; right; exists k.
  - apply in_seq in A. apply Nat.eqb_eq in B. destruct supported; split; [auto|lia || discriminate|auto|lia].
  - split; [|now apply Nat.eqb_eq]. apply in_seq. destruct B as [L P].
    destruct supported; [simpl; lia|specialize (P eq_refl); simpl; lia].
Qed.

(* generic/074: block units. The pinned geometries are even block counts,
   including the alternating-write runs. One completed generation per
   (child, file) key: a mapped run sets EOF before stores; a sparse pwrite
   run reaches EOF at the last stored block, not the final skipped block. *)
Definition fstest_eof mapped sparse pairs :=
  if sparse && negb mapped then 2 * pairs - 1 else 2 * pairs.
Definition pattern round child index block := (round + child + index + block) mod 256.
Definition generate mapped sparse pairs round child index :=
  File (fstest_eof mapped sparse pairs) (fun block =>
    if sparse && Nat.odd block then 0 else pattern round child index block).
Definition files := nat -> nat -> file.
Definition replace (before : files) mapped sparse pairs round child index : files :=
  fun c i => if (c =? child) && (i =? index)
             then generate mapped sparse pairs round child index else before c i.

Theorem other_child_file_unchanged before mapped sparse pairs round child index c i :
  c <> child \/ i <> index ->
  replace before mapped sparse pairs round child index c i = before c i.
Proof.
  intros [C|I]; unfold replace.
  - apply Nat.eqb_neq in C. now rewrite C.
  - apply Nat.eqb_neq in I. now rewrite I, andb_false_r.
Qed.

Theorem independent_generations_commute before mapped sparse pairs r1 r2 c1 i1 c2 i2 c i :
  c1 <> c2 \/ i1 <> i2 ->
  replace (replace before mapped sparse pairs r1 c1 i1) mapped sparse pairs r2 c2 i2 c i =
  replace (replace before mapped sparse pairs r2 c2 i2) mapped sparse pairs r1 c1 i1 c i.
Proof.
  intros H. unfold replace.
  destruct ((c =? c2) && (i =? i2)) eqn:B,
           ((c =? c1) && (i =? i1)) eqn:A; try reflexivity.
  apply andb_true_iff in A, B. destruct A as [C I], B as [C' I'].
  apply Nat.eqb_eq in C, I, C', I'. destruct H; congruence.
Qed.

Definition fstest_block mapped sparse pairs round child index block :=
  read (generate mapped sparse pairs round child index) block.

Theorem replacement_ignores_old_image before mapped sparse pairs round child index block :
  read (replace before mapped sparse pairs round child index child index) block =
  fstest_block mapped sparse pairs round child index block.
Proof. unfold replace, fstest_block. now rewrite !Nat.eqb_refl. Qed.

Theorem sparse_odd_block_zero mapped pairs round child index block :
  Nat.odd block = true -> block < fstest_eof mapped true pairs ->
  fstest_block mapped true pairs round child index block = Some 0.
Proof.
  intros O E. apply Nat.ltb_lt in E.
  unfold fstest_block, generate, read. cbn [contents eof]. now rewrite E, O.
Qed.

Theorem written_block_exact mapped sparse pairs round child index block :
  (sparse = false \/ Nat.odd block = false) -> block < fstest_eof mapped sparse pairs ->
  fstest_block mapped sparse pairs round child index block = Some (pattern round child index block).
Proof.
  intros [S|O] E; apply Nat.ltb_lt in E;
    unfold fstest_block, generate, read; cbn [eof contents].
  - now rewrite E, S.
  - now rewrite E, O, andb_false_r.
Qed.

Theorem sparse_tail_only_in_mapped_image pairs round child index :
  0 < pairs ->
  fstest_block true true pairs round child index (2 * pairs - 1) = Some 0 /\
  fstest_block false true pairs round child index (2 * pairs - 1) = None.
Proof.
  intros P. split.
  - apply sparse_odd_block_zero; [|unfold fstest_eof; cbn; lia].
    destruct pairs; [lia|].
    replace (2 * S pairs - 1) with (S (2 * pairs)) by lia.
    rewrite Nat.odd_succ, Nat.even_mul; reflexivity.
  - apply read_eof. reflexivity.
Qed.
