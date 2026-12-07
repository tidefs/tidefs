(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

Inductive digit := A | B | C | D.
Definition alphabet := [A; B; C; D].
Definition eqd : forall x y : digit, {x=y}+{x<>y}.
Proof. decide equality. Defined.
Definition eqw := list_eq_dec eqd.
Definition word := list digit.
Lemma alphabet_full d : In d alphabet.
Proof. destruct d; cbv; tauto. Qed.

(* The four-process generator splits the FINAL letter. No particular
   schedule or directory enumeration order is observable after wait(). *)
Definition assigned n d (w : word) := exists prefix, length prefix = n /\ w = prefix ++ [d].
Theorem final_partition n w : length w = S n -> exists! d, assigned n d w.
Proof.
  induction w using rev_ind; [discriminate|]. rewrite length_app; simpl. intro Len.
  exists x. split; [exists w; split; [lia|reflexivity]|].
  intros y [p [_ E]]. now apply app_inj_tail in E as [_ ->].
Qed.

(* Radix buckets allow arbitrary order without trusting a sort, hash or
   string collation. Counting entries alone cannot check a bucket. *)
Fixpoint tails d (xs : list word) := match xs with [] => [] | w::rest =>
  match w with h::t => if eqd h d then t :: tails d rest else tails d rest
             | [] => tails d rest end end.
Lemma count_tails xs d w : count_occ eqw (tails d xs) w = count_occ eqw xs (d::w).
Proof.
  induction xs as [|[|h t] xs IH]; cbn [tails count_occ]; auto.
  destruct (eqd h d), (eqw (h::t) (d::w)); cbn [count_occ];
      try destruct (eqw t w); congruence.
Qed.
Fixpoint once depth (xs : list word) := match depth with
  | 0 => count_occ eqw xs [] =? 1
  | S k => forallb (fun d => once k (tails d xs)) alphabet end.
Theorem once_exact n xs : once n xs = true <->
  forall w, length w = n -> count_occ eqw xs w = 1.
Proof.
  revert xs. induction n as [|n IH]; intro xs; cbn [once].
  - rewrite Nat.eqb_eq. split; [intros E [|h t] H; congruence || discriminate|auto].
  - rewrite forallb_forall. split.
    + intros Complete [|d w] L; [discriminate|]. rewrite <- count_tails.
      apply (proj1 (IH _) (Complete d (alphabet_full d))). now injection L.
    + intros All d _. apply IH. intros w L. rewrite count_tails. apply All. cbn; congruence.
Qed.
Definition exact n xs := forallb (fun w : word => length w =? n) xs && once n xs.
Theorem exact_spec n xs : exact n xs = true <->
  (forall w, In w xs -> length w = n) /\ (forall w, length w = n -> count_occ eqw xs w = 1).
Proof.
  unfold exact. rewrite andb_true_iff, forallb_forall, once_exact.
  split; intros [Scope All]; split; auto; intros w I; specialize (Scope w I); now apply Nat.eqb_eq.
Qed.

Definition row (single multi : list word) := exact 6 single && exact 6 multi.
Corollary row_exact single multi : row single multi = true <->
  forall xs, xs = single \/ xs = multi ->
  (forall w, In w xs -> length w = 6) /\ (forall w, length w = 6 -> count_occ eqw xs w = 1).
Proof. unfold row; rewrite andb_true_iff, !exact_spec; firstorder subst; auto. Qed.

(* permname uses creat/close, never link, mkdir, or write for this row. The
   sampled properties belong to the directory entry itself (lstat). *)
Inductive object_state := Gone | Present (regular empty one_link : bool).
Definition wanted := Present true true true.
Definition proper st := match st with Present r e l => r && e && l | Gone => false end.
Definition entries_ok (xs : list (word * object_state)) :=
  exact 6 (map fst xs) && forallb (fun x => proper (snd x)) xs.
Definition files_row single multi := entries_ok single && entries_ok multi.
Lemma proper_spec st : proper st = true <-> st = wanted.
Proof. destruct st as [|[] [] []]; cbv; intuition discriminate. Qed.
Theorem entries_spec xs : entries_ok xs = true <->
  (forall w, In w (map fst xs) -> length w = 6) /\
  (forall w, length w = 6 -> count_occ eqw (map fst xs) w = 1) /\
  (forall x, In x xs -> snd x = wanted).
Proof.
  unfold entries_ok. rewrite andb_true_iff, exact_spec, forallb_forall.
  split; [intros [[L C] H]; split; [exact L|split; [exact C|]]
         |intros [L [C H]]; split; [now split|]];
    intros x I; apply proper_spec; exact (H x I).
Qed.
Corollary files_row_spec a b : files_row a b = true <->
  row (map fst a) (map fst b) = true /\ (forall x, In x (a ++ b) -> snd x = wanted).
Proof.
  unfold files_row, entries_ok, row. rewrite !andb_true_iff, !forallb_forall.
  split.
  - intros [[A P] [B Q]]. split; [now split|]. intros x I; apply in_app_iff in I.
    apply proper_spec. destruct I as [I|I]; [exact (P x I)|exact (Q x I)].
  - intros [[A B] P]. split; split; try assumption;
      intros x I; apply proper_spec; apply P; apply in_app_iff; auto.
Qed.
