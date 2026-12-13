(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Join at the first page with distinct child bindings for the two edits.
   A slot is local to this exact verified page, not a byte offset. A
   reference represents the entire scoped record identity. The caller
   supplies checked child edits from the same view and frontier. Their
   generated pages are not yet selected. *)
Record edit := Edit { view : nat; slot : nat; prior : nat;
                      successor : nat; staged_pages : nat }.

Fixpoint replace (i r : nat) (xs : list nat) : list nat :=
  match xs with
  | [] => []
  | x :: tail => match i with
                 | 0 => r :: tail
                 | S rem => x :: replace rem r tail
                 end
  end.

Lemma replace_length i r xs : length (replace i r xs) = length xs.
Proof. revert i; induction xs; intros [|i]; simpl; auto. Qed.

Lemma replaced i p r xs : nth_error xs i = Some p ->
  nth_error (replace i r xs) i = Some r.
Proof.
  revert i; induction xs as [|x tail IH]; intros [|i] H;
    simpl in *; try discriminate; auto.
Qed.

Lemma retained i j r xs : i <> j -> nth_error (replace i r xs) j = nth_error xs j.
Proof.
  revert i j; induction xs as [|x tail IH]; intros [|i] [|j] NE;
    simpl in *; try reflexivity; try contradiction.
  apply IH; congruence.
Qed.

Definition bound a b := S (staged_pages a + staged_pages b).
Definition validates chosen xs e :=
  (chosen =? view e) &&
  match nth_error xs (slot e) with Some r => r =? prior e | None => false end.

Definition join chosen credit xs a b : option (list nat) :=
  if validates chosen xs a && validates chosen xs b &&
     negb (slot a =? slot b) && (bound a b <=? credit)
  then Some (replace (slot b) (successor b) (replace (slot a) (successor a) xs))
  else None.

Lemma validates_exact chosen xs e : validates chosen xs e = true <->
  chosen = view e /\ nth_error xs (slot e) = Some (prior e).
Proof.
  unfold validates. destruct (nth_error xs (slot e)); rewrite andb_true_iff, Nat.eqb_eq.
  - rewrite Nat.eqb_eq. split; intros [V M]; split; auto; congruence.
  - split; intros [_ M]; discriminate.
Qed.

Theorem join_needs_both_exact chosen credit xs a b ys :
  join chosen credit xs a b = Some ys ->
  (chosen = view a /\ nth_error xs (slot a) = Some (prior a)) /\
  (chosen = view b /\ nth_error xs (slot b) = Some (prior b)) /\
  slot a <> slot b /\ bound a b <= credit.
Proof.
  unfold join. destruct (_ && _ && _ && _) eqn:B; try discriminate.
  intros _. apply andb_true_iff in B as [B Credit].
  apply andb_true_iff in B as [B Different]. apply andb_true_iff in B as [A B].
  apply validates_exact in A, B. apply negb_true_iff, Nat.eqb_neq in Different.
  apply Nat.leb_le in Credit. tauto.
Qed.

Theorem join_preserves_other_references chosen credit xs a b ys :
  join chosen credit xs a b = Some ys -> length ys = length xs /\
    nth_error ys (slot a) = Some (successor a) /\
    nth_error ys (slot b) = Some (successor b) /\
    (forall other, other <> slot a -> other <> slot b ->
                 nth_error ys other = nth_error xs other).
Proof.
  intro J. pose proof J as Valid. apply join_needs_both_exact in Valid as [[_ A] [[_ B] [D _]]].
  unfold join in J. destruct (_ && _ && _ && _); try discriminate.
  inversion J; subst ys; clear J.
  rewrite !replace_length. split; [reflexivity|].
  split.
  - rewrite retained by congruence. eauto using replaced.
  - split.
    + eapply replaced. rewrite retained by exact D. exact B.
    + intros o OA OB. now rewrite !retained by congruence.
Qed.

Theorem join_refuses_stale_or_overlapping chosen credit xs a b :
  chosen <> view a \/ chosen <> view b \/
  nth_error xs (slot a) <> Some (prior a) \/
  nth_error xs (slot b) <> Some (prior b) \/
  slot a = slot b \/ credit < bound a b ->
  join chosen credit xs a b = None.
Proof.
  intros Reject. destruct (join chosen credit xs a b) eqn:J; [|reflexivity].
  apply join_needs_both_exact in J as [[VA A] [[VB B] [D C]]].
  intuition lia.
Qed.

Theorem swap_edits_same_join chosen credit xs a b :
  join chosen credit xs a b = join chosen credit xs b a.
Proof.
  assert (Comm : forall ys i j av bv, i <> j ->
    replace j bv (replace i av ys) = replace i av (replace j bv ys)).
  { intro ys; induction ys as [|y tail IH]; intros [|i] [|j] av bv D;
      cbn; try reflexivity; try contradiction. f_equal. apply IH. congruence. }
  unfold join. rewrite (andb_comm (validates chosen xs b) (validates chosen xs a)),
    (Nat.eqb_sym (slot b) (slot a)).
  assert (bound b a = bound a b) by (unfold bound; lia). rewrite H.
  destruct (bound a b <=? credit), (validates chosen xs a), (validates chosen xs b),
    (slot a =? slot b) eqn:D; cbn; try reflexivity.
  f_equal. apply Comm, Nat.eqb_neq, D.
Qed.

(* The join itself needs one page when it only replaces two child roots.
   Each child edit can have internal splits. If either replaces its one
   child root with multiple references, this join is not its allocator. *)
Definition from_left := Edit 9 0 11 21 3.
Definition from_right := Edit 9 2 13 23 5.
Example funded_join : join 9 9 [11; 12; 13; 14] from_left from_right =
  Some [21; 12; 23; 14].
Proof. reflexivity. Qed.
Example no_half_join : join 9 8 [11; 12; 13; 14] from_left from_right = None.
Proof. reflexivity. Qed.
