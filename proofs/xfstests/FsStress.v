(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia Permutation.
Require Import DirStress.
Import ListNotations.

(* The restricted run permits eight operation families; a run is not required
   to sample every family. Counts are of returned handlers, not successful I/O. *)
Record worker := W { slot:nat; pid:nat; root:nat; named:nat; other:nat }.
Definition row := [(1,false);(20,false);(4,true)].
Definition ok_worker limit restricted (ids:list nat) (roots:list (option nat)) w :=
  match nth_error ids (slot w), nth_error roots (slot w) with
  | Some p, Some (Some r) => (pid w =? p) && (root w =? r) &&
      (named w + other w =? limit) && (negb restricted || (other w =? 0))
  | _,_ => false end.
Lemma ok_worker_exact limit restricted ids roots w : ok_worker limit restricted ids roots w = true <->
  nth_error ids (slot w) = Some (pid w) /\ nth_error roots (slot w) = Some (Some (root w)) /\
  named w + other w = limit /\ (restricted=true -> other w=0).
Proof. unfold ok_worker. destruct (nth_error ids (slot w)) as [p|],
  (nth_error roots (slot w)) as [[r|]|]; try (split; intuition discriminate).
  rewrite !andb_true_iff, !Nat.eqb_eq. destruct restricted; cbn; try rewrite Nat.eqb_eq; intuition congruence. Qed.
Definition unique xs := length (nodup Nat.eq_dec xs) =? length xs.
Lemma unique_exact xs : unique xs=true <-> NoDup xs.
Proof. unfold unique; rewrite Nat.eqb_eq. split; intro H; [|now rewrite (nodup_fixed_point Nat.eq_dec H)].
  apply (Permutation_NoDup (l:=nodup Nat.eq_dec xs)); [|apply NoDup_nodup].
  apply NoDup_Permutation_bis; [apply NoDup_nodup|lia|]. intros x I; now apply nodup_In in I. Qed.
Definition accepts n limit restricted ids roots (ws:list worker) (joins:list (nat*outcome)) :=
  (length ids =? n) && (length roots =? n) && unique ids && unique (map root ws) &&
  same_jobs Nat.eq_dec (map slot ws) (seq 0 n) && same_jobs Nat.eq_dec (map fst joins) ids &&
  forallb success joins && forallb (ok_worker limit restricted ids roots) ws.
Theorem accepts_exact n lim restricted ids roots ws joins : accepts n lim restricted ids roots ws joins=true <->
  length ids=n /\ length roots=n /\ NoDup ids /\ NoDup (map root ws) /\
  Permutation (map slot ws) (seq 0 n) /\ Permutation (map fst joins) ids /\
  (forall p o, In (p,o) joins -> o=Exited 0) /\
  (forall w, In w ws -> nth_error ids (slot w)=Some (pid w) /\
     nth_error roots (slot w)=Some (Some (root w)) /\ named w + other w=lim /\
     (restricted=true -> other w=0)).
Proof.
  unfold accepts. rewrite !andb_true_iff, !Nat.eqb_eq, !unique_exact, !same_jobs_exact, !forallb_forall.
  assert (W : (forall x, In x joins -> success x=true) <-> (forall p o, In (p,o) joins -> o=Exited 0)).
  { split; [intros H p o I; now apply (proj1 (success_exact p o)), H|
            intros H [p o] I; now apply (proj2 (success_exact p o)), (H p o)]. }
  rewrite W. setoid_rewrite ok_worker_exact. tauto.
Qed.
