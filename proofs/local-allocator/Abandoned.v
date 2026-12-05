(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.

(* One bit per observed byte: true means nonzero. A hole guarantees zeros;
   data makes no promise. Extent boundaries may fall inside a member block. *)
Inductive extent := Hole (bytes : nat) | Data (nonzero : list bool).

Definition contents (e : extent) : list bool :=
  match e with Hole n => repeat false n | Data bs => bs end.
Definition image es := flat_map contents es.

(* The dense specification visits every byte from left to right, retaining
   the exclusive end of the last nonzero byte, or the incoming frontier. *)
Fixpoint dense (bs : list bool) (pos best : nat) : nat :=
  match bs with
  | [] => best
  | b :: rest => dense rest (S pos) (if b then S pos else best)
  end.

(* Within a data extent the importer reads from the right and stops at its
   first nonzero byte. The stop position is exclusive. *)
Fixpoint backward (right_to_left : list bool) (stop best : nat) : nat :=
  match right_to_left with
  | [] => best
  | true :: _ => stop
  | false :: rest => backward rest (pred stop) best
  end.

Fixpoint scan (es : list extent) (pos best : nat) : nat :=
  match es with
  | [] => best
  | Hole n :: rest => scan rest (pos + n) best
  | Data bs :: rest =>
      let stop := pos + length bs in
      scan rest stop (backward (rev bs) stop best)
  end.

Lemma dense_app : forall a b pos best,
  dense (a ++ b) pos best = dense b (pos + length a) (dense a pos best).
Proof.
  induction a as [|x xs IH]; intros; simpl.
  - now rewrite Nat.add_0_r.
  - rewrite IH. now replace (pos + S (length xs)) with (S pos + length xs) by lia.
Qed.

Lemma backward_dense : forall bs pos best,
  backward (rev bs) (pos + length bs) best = dense bs pos best.
Proof.
  induction bs using rev_ind; intros; [reflexivity|].
  rewrite rev_app_distr, length_app, dense_app. simpl.
  replace (pos + (length bs + 1)) with (S (pos + length bs)) by lia.
  destruct x; simpl; auto.
Qed.

Lemma dense_hole : forall n pos best, dense (repeat false n) pos best = best.
Proof. induction n; simpl; auto. Qed.

Theorem sparse_equals_dense : forall es pos best,
  scan es pos best = dense (image es) pos best.
Proof.
  induction es as [|[n|bs] es IH]; intros; [reflexivity| |];
    simpl; rewrite IH, dense_app.
  - now rewrite dense_hole, repeat_length.
  - now rewrite backward_dense.
Qed.

(* This is an exact frontier, not just a safe overestimate that can leak all
   free space. [best <= pos] holds at scan entry and each extent boundary. *)
Lemma dense_limit : forall bs pos best limit, best <= pos ->
  (dense bs pos best <= limit <->
   best <= limit /\ forall i, nth_error bs i = Some true -> pos + i < limit).
Proof.
  induction bs as [|b rest IH]; intros pos best limit H; simpl.
  - split; [intros; split; auto; intros [|i]; discriminate|tauto].
  - rewrite IH by (destruct b; lia). split.
    + intros [Hbest Htail]. split; [destruct b; lia|].
      intros [|i] Hi; simpl in Hi.
      * inversion Hi; subst; lia.
      * specialize (Htail i Hi); lia.
    + intros [Hbest Hall]. split.
      * destruct b; auto. specialize (Hall 0 eq_refl); lia.
      * intros i Hi. specialize (Hall (S i) Hi); lia.
Qed.

(* An aligned frontier for block size S width. For a nonzero byte at index
   last, this is precisely ((last / block) + 1) * block in the importer. *)
Definition align_end (width finish : nat) : nat :=
  match finish with 0 => 0 | S last => S (last / S width) * S width end.

Lemma align_limit : forall width finish k,
  align_end width finish <= k * S width <-> finish <= k * S width.
Proof.
  intros width [|last] k; [reflexivity|]. unfold align_end.
  pose proof (Nat.div_mod last (S width) ltac:(lia)).
  pose proof (Nat.mod_upper_bound last (S width) ltac:(lia)).
  split; intro Hle.
  - nia.
  - apply Nat.mul_le_mono_r. apply Nat.Div0.div_lt_upper_bound. now rewrite Nat.mul_comm.
Qed.

(* Characterize all safe candidate block boundaries: the computed watermark
   is the least one that covers the old frontier and every observed nonzero
   byte. In particular any torn recovery write visible on a second import is
   covered even if the old root and a different hole/data partition return. *)
Theorem recovered_allocation_limit : forall es start width k,
  align_end width (scan es start start) <= k * S width <->
  start <= k * S width /\ forall i, nth_error (image es) i = Some true ->
                                          start + i < k * S width.
Proof. intros. rewrite align_limit, sparse_equals_dense. apply dense_limit; lia. Qed.
