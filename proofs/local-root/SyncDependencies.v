(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One verified snapshot of the Pool's outstanding replay units. The rank
   is topological, not an I/O completion number. An already covered base
   and the carrier's choice of initial obligations are inputs. *)
Definition marks := nat -> bool.
Definition covers (big small : marks) := forall i, small i = true -> big i = true.
Definition either (x y : marks) : marks := fun i => x i || y i.

Section Snapshot.
Variable pred : nat -> marks.
Hypothesis older : forall i j, pred i j = true -> j < i.
Definition closed n (x : marks) :=
  forall i j, i < n -> x i = true -> pred i j = true -> x j = true.
Definition visit i (x : marks) : marks := if x i then either x (pred i) else x.
Fixpoint sweep n (x : marks) : marks :=
  match n with 0 => x | S i => sweep i (visit i x) end.

Lemma visit_keeps i x : covers (visit i x) x.
Proof.
  unfold covers, visit, either. intros j H. destruct (x i); now rewrite H.
Qed.
Lemma sweep_keeps n x : covers (sweep n x) x.
Proof.
  revert x. induction n; intros x j H; [exact H|].
  apply IHn. now apply visit_keeps.
Qed.
Lemma settled n x j : n <= j -> sweep n x j = x j.
Proof.
  revert x. induction n; intros x H; [reflexivity|].
  cbn [sweep]. rewrite IHn by lia. unfold visit, either.
  destruct (x n); [|reflexivity]. destruct (pred n j) eqn:E.
  - apply older in E. lia.
  - apply orb_false_r.
Qed.
Theorem complete n x : closed n (sweep n x).
Proof.
  revert x. induction n; intros x i j B H E; [lia|].
  destruct (Nat.eq_dec i n) as [->|N].
  - cbn [sweep] in H |- *. rewrite settled in H by lia.
    apply sweep_keeps. unfold visit, either in H |- *. destruct (x n) eqn:X.
    + now rewrite E, orb_true_r.
    + congruence.
  - exact (IHn (visit n x) i j ltac:(lia) H E).
Qed.
Theorem least n x y : covers y x -> closed n y -> covers y (sweep n x).
Proof.
  revert x. induction n; intros x C D; [exact C|].
  cbn [sweep]. apply IHn.
  - unfold visit. destruct (x n) eqn:E; [|exact C].
    intros j H. apply orb_true_iff in H as [H|H]; [now apply C|].
    exact (D n j (Nat.lt_succ_diag_r n) (C n E) H).
  - intros i j B. apply D. lia.
Qed.

(* Work may be shared on a common view. This does not merge reply floors. *)
Theorem batch n a b i :
  sweep n (either a b) i = either (sweep n a) (sweep n b) i.
Proof.
  apply Bool.eq_true_iff_eq. split.
  - apply least.
    + intros j H. apply orb_true_iff. apply orb_true_iff in H as [H|H];
        [left|right]; now apply sweep_keeps.
    + intros j k B H E. apply orb_true_iff. apply orb_true_iff in H as [H|H];
        [left|right]; eapply complete; eauto.
  - intro H. apply orb_true_iff in H as [H|H].
    + refine (least n a _ _ (complete n (either a b)) i H).
      intros j A. apply sweep_keeps. now apply orb_true_iff; left.
    + refine (least n b _ _ (complete n (either a b)) i H).
      intros j B. apply sweep_keeps. now apply orb_true_iff; right.
Qed.
End Snapshot.

Print Assumptions complete.
Print Assumptions least.
Print Assumptions batch.
