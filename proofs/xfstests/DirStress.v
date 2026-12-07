(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia Permutation.
Import ListNotations.

(* Launch slots are ordered; completions and wait results can arrive in any
   order. Compare multisets, not sets: a second copy cannot replace a worker. *)
Section Bag.
  Context {A:Type} (dec:forall x y:A,{x=y}+{x<>y}).
  Definition same_jobs (xs ys:list A) := forallb (fun a =>
    count_occ dec xs a =? count_occ dec ys a) (xs++ys).
  Lemma same_jobs_exact xs ys : same_jobs xs ys = true <-> Permutation xs ys.
  Proof.
    unfold same_jobs; rewrite forallb_forall, (Permutation_count_occ dec). split.
    - intros H x. destruct (in_dec dec x (xs++ys)) as [I|N]; [apply Nat.eqb_eq; auto|].
      rewrite in_app_iff in N. assert (L : ~ In x xs) by tauto. assert (R : ~ In x ys) by tauto.
      now rewrite (proj1 (count_occ_not_In dec _ _) L), (proj1 (count_occ_not_In dec _ _) R).
    - intros H x _. apply Nat.eqb_eq; auto.
  Qed.
End Bag.
Record work := Report {slot:nat; pid:nat; directory:nat; creates:nat; scrambles:nat; sweeps:nat}.
Definition work_eq : forall x y:work,{x=y}+{x<>y}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Fixpoint planned first sharing files (ids:list nat) := match ids with
  | [] => [] | p::rest => Report first p (first/sharing) files (2*files) files ::
      planned (S first) sharing files rest end.
Definition row := [(1,1);(5,1);(5,5)].
Inductive outcome := Exited (code:nat) | Signaled (signal:nat).
Definition success (w:nat*outcome) := match snd w with Exited code => code =? 0 | Signaled _ => false end.
Lemma success_exact p o : success (p,o) = true <-> o = Exited 0.
Proof. destruct o; unfold success; cbn [snd]; [rewrite Nat.eqb_eq|]; intuition congruence. Qed.
Definition accepts n sharing files ids reports (waits:list (nat*outcome)) clean :=
  (length ids =? n) && (length (nodup Nat.eq_dec ids) =? n) &&
  same_jobs work_eq reports (planned 0 sharing files ids) &&
  same_jobs Nat.eq_dec (map fst waits) ids && forallb success waits && clean.
Theorem accepts_exact n sharing files ids reports waits clean :
  accepts n sharing files ids reports waits clean = true <->
  length ids = n /\ NoDup ids /\ Permutation reports (planned 0 sharing files ids) /\
  Permutation (map fst waits) ids /\ (forall p o, In (p,o) waits -> o = Exited 0) /\ clean=true.
Proof.
  unfold accepts. rewrite !andb_true_iff, !Nat.eqb_eq, !same_jobs_exact, forallb_forall.
  assert (W : (forall x, In x waits -> success x = true) <->
              (forall p o, In (p,o) waits -> o = Exited 0)).
  { split; [intros H p o I; now apply (proj1 (success_exact p o)), H|
            intros H [p o] I; now apply (proj2 (success_exact p o)), (H p o)]. }
  rewrite W.
  assert (U : length (nodup Nat.eq_dec ids) = length ids <-> NoDup ids).
  { split; intro H; [|now rewrite (nodup_fixed_point Nat.eq_dec H)].
    apply (Permutation_NoDup (l:=nodup Nat.eq_dec ids)); [|apply NoDup_nodup].
    apply NoDup_Permutation_bis; [apply NoDup_nodup|lia|]. unfold incl. intros a I. now apply nodup_In in I. }
  intuition (subst; intuition).
Qed.

(* During the last sweep for a directory no later create/rename is allowed in
   this lemma. Interleaved removers may erase arbitrary additional entries.
   This is a sufficient condition for quiescent emptiness, not a prescribed
   syscall interleaving or an assumption that all attempts succeeded. *)
Inductive sweep : list nat -> (nat -> Prop) -> (nat -> Prop) -> Prop :=
 | Finished d : sweep [] d d
 | Scanned k ks before middle after : (forall x, middle x -> before x) -> ~middle k ->
       sweep ks middle after -> sweep (k::ks) before after.
Theorem sweep_floor keys before after : sweep keys before after ->
  forall x, after x -> before x /\ ~ In x keys.
Proof. induction 1; cbn; firstorder subst; auto. Qed.
Corollary last_sweep_empty keys before after : sweep keys before after ->
  (forall x,before x -> In x keys) -> forall x, ~after x.
Proof. intros S All x Live. destruct (sweep_floor _ _ _ S x Live); auto. Qed.
