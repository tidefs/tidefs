(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* Fixed roster of exact member incarnations. Compare obligations, not
   just the targets that happen to hold the snapshot when cloned. Each
   required cut needs ONE covering case, not a union of separate cuts. *)
Definition contains_cut (roster : list nat) (need have : loss) :=
  forallb (fun m => negb (need m) || have m) roster.
Definition shareable roster (birth requested : list loss) :=
  forallb (fun need => existsb (contains_cut roster need) birth) requested.
Definition on_roster roster path :=
  forall d, In d path -> forall t, In t (locations d) -> In (member t) roster.

(* The path can be the result of ANY future repair that still meets the
   pinned birth policy. No lineage edge or source catalog entry is used. *)
Theorem shared_after_repair roster birth requested path :
  shareable roster birth requested = true ->
  on_roster roster path -> protected path birth = true ->
  protected path requested = true.
Proof.
  unfold shareable, protected. rewrite !forallb_forall.
  intros S R B need N. specialize (S need N).
  apply existsb_exists in S as [have [H C]]. specialize (B have H).
  unfold complete in *. apply andb_true_iff in B as [Len All].
  apply andb_true_iff. split; [exact Len|].
  apply forallb_forall. intros d D. apply forallb_forall with (x:=d) in All; [|exact D].
  unfold survives in *. apply andb_true_iff in All as [K Good].
  apply andb_true_iff. split; [exact K|].
  eapply larger_loss_covers_subsets_for_shard_count; [|exact Good].
  unfold covers_on. apply forallb_forall. intros t T.
  unfold contains_cut in C. rewrite forallb_forall in C. apply C. now apply (R d D).
Qed.

(* Chaining a clone or restoral across a policy boundary needs no new
   assumption about the old layout as long as BOTH comparisons use this
   same roster. A topology change requires fresh evidence. *)
Theorem share_through_two_edges roster old middle current :
  shareable roster old middle = true -> shareable roster middle current = true ->
  shareable roster old current = true.
Proof.
  unfold shareable. rewrite !forallb_forall. intros A B c C.
  specialize (B c C). apply existsb_exists in B as [m [M MC]].
  specialize (A m M). apply existsb_exists in A as [o [O OM]].
  apply existsb_exists. exists o. split; [exact O|].
  unfold contains_cut in *. rewrite forallb_forall in OM, MC |- *.
  intros x X. specialize (OM x X). specialize (MC x X).
  destruct (c x), (m x), (o x); simpl in *; congruence.
Qed.

(* Members 0 and 1 are in one site, 2 in a second, 3 in a third.
   Two copies initially span sites. A disk-only repair can move the
   second copy next to the first and preserve every single-disk case. *)
Definition disks := map by_members [[]; [0]; [1]; [2]; [3]].
Definition site_cases := by_members [] :: sites.
Definition adjacent := [Dep 1 [Target 0 0; Target 0 1]].
Example accidental_separation_is_not_a_promise :
  protected [shared_root] site_cases = true /\
  protected adjacent disks = true /\ protected adjacent site_cases = false /\
  shareable [0;1;2;3] disks site_cases = false /\
  shareable [0;1;2;3] site_cases disks = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions shared_after_repair.
Print Assumptions share_through_two_edges.
