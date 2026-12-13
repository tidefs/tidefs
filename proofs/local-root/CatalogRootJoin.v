(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Sorting.Permutation.
Import ListNotations.

(* IDs stand for whole stable identities. Kinds stand for the exact tags.
   The ordered index contains only the ID and kind copied from each row;
   sorting permutes those pairs. The typed-root table has unique keys. *)
Definition catalog := list (nat * nat).
Record root := { key : nat; claimed : nat; kind : nat }.
Definition ids (rows : catalog) := map fst rows.
Definition keys (roots : list root) := map key roots.
Definition exact_binding (rows : catalog) (r : root) : Prop :=
  key r = claimed r /\ In (key r, kind r) rows.
Definition complete rows roots :=
  NoDup (ids rows) /\ Forall (exact_binding rows) roots /\
  incl (ids rows) (keys roots).

Lemma exact_bindings_cover_keys rows roots :
  Forall (exact_binding rows) roots -> incl (keys roots) (ids rows).
Proof.
  intros H id Hit. apply in_map_iff in Hit as [r [<- InRoot]].
  apply Forall_forall with (x:=r) in H; [|exact InRoot].
  apply in_map_iff. exists (key r, kind r). destruct H; auto.
Qed.

Lemma permuted_identity_and_kind rows index :
  Permutation rows index -> forall r,
  exact_binding rows r <-> exact_binding index r.
Proof.
  intros P r. unfold exact_binding. split; intros [E H]; split; auto.
  - eapply Permutation_in; [exact P|exact H].
  - eapply Permutation_in; [apply Permutation_sym; exact P|exact H].
Qed.

(* The final count can replace a second lookup for every catalog entry.
   It is sound only after checking uniqueness and every typed-root row. *)
Theorem complete_join_exact rows index roots :
  Permutation rows index -> NoDup (keys roots) ->
  (NoDup (ids index) /\ Forall (exact_binding index) roots /\
   length index = length roots) <-> complete rows roots.
Proof.
  intros P R. pose proof (Permutation_map fst P) as I.
  pose proof (Permutation_length P) as L. unfold complete.
  assert (F : Forall (exact_binding index) roots <-> Forall (exact_binding rows) roots).
  { repeat rewrite Forall_forall. split; intros H r Hr; specialize (H r Hr).
    - apply (proj2 (permuted_identity_and_kind rows index P r)); assumption.
    - apply (proj1 (permuted_identity_and_kind rows index P r)); assumption. }
  rewrite F. rewrite <- L. split.
  - intros [N [B E]]. split.
    + exact (Permutation_NoDup (Permutation_sym I) N).
    + split; [exact B|]. apply NoDup_length_incl; [exact R| |now apply exact_bindings_cover_keys].
      unfold ids, keys. now rewrite !map_length, E.
  - intros [N [B C]]. split.
    + exact (Permutation_NoDup I N).
    + split; [exact B|]. apply Nat.le_antisymm.
      * pose proof (NoDup_incl_length N C) as S. unfold ids, keys in S. now rewrite !map_length in S.
      * pose proof (NoDup_incl_length R (exact_bindings_cover_keys _ _ B)) as S.
        unfold ids, keys in S. now rewrite !map_length in S.
Qed.

(* A duplicate can otherwise replace a missing identity and keep the count. *)
Example duplicate_cannot_cover_orphan :
  ~ complete [(1, 0); (1, 0)]
      [{| key:=1; claimed:=1; kind:=0 |}; {| key:=2; claimed:=2; kind:=0 |}].
Proof.
  intros [N _]. change (NoDup [1; 1]) in N.
  inversion N as [|x tail notin rest]; subst. apply notin. now left.
Qed.

Print Assumptions complete_join_exact.
Print Assumptions duplicate_cannot_cover_orphan.
