(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope.
Import ListNotations.

(* One selected generation. Each path is the complete, nonempty list of
   dependencies needed for recovery, including its typed root. Member IDs
   and masks refer to the same authenticated topology. A mirror needs one
   surviving index; a k+m stripe needs k distinct verified indices. This is
   survivability, not the full-width admission check or authority to serve. *)
Record dependency := Dep { needed : nat; locations : list target }.
Definition survives (cut : loss) d :=
  (0 <? needed d) && recoverable (needed d) cut (locations d).
Definition complete (path : list dependency) (cut : loss) :=
  (0 <? length path) && forallb (survives cut) path.

Record view := View { promised : list loss; own : list dependency }.
Definition cases v := by_members [] :: promised v.
Definition protected path cuts := forallb (complete path) cuts.

(* Check common metadata once against the union of obligations, rather
   than imposing the union on every private payload. Duplicated cases are
   harmless. No union of the *members* in independent cuts is implied. *)
Definition jointly_covered common views :=
  protected common (flat_map cases views) &&
  forallb (fun v => protected (own v) (cases v)) views.

Theorem exact_shared_obligations common views :
  jointly_covered common views = true <->
  forall v, In v views -> forall cut, In cut (cases v) ->
    complete common cut = true /\ complete (own v) cut = true.
Proof.
  unfold jointly_covered, protected. rewrite andb_true_iff, !forallb_forall.
  split.
  - intros [Shared Private] v V cut C. split.
    + apply Shared. apply in_flat_map. now exists v.
    + specialize (Private v V). rewrite forallb_forall in Private. auto.
  - intro Every. split.
    + intros cut C. apply in_flat_map in C as [v [V H]]. now apply (Every v V cut H).
    + intros v V. apply forallb_forall. intros cut C. now apply (Every v V cut C).
Qed.

(* The publication path may group views by subtree. Joining two groups
   neither drops an old obligation nor adds a cross-dataset requirement. *)
Theorem combine_groups common left right :
  jointly_covered common (left ++ right) =
  (jointly_covered common left && jointly_covered common right).
Proof.
  unfold jointly_covered, protected. rewrite flat_map_app, !forallb_app.
  destruct (forallb (complete common) (flat_map cases left)),
           (forallb (complete common) (flat_map cases right)); simpl;
    try reflexivity. now rewrite andb_false_r.
Qed.

(* A 2+1 stripe survives any one site loss only with at most one index
   in each lost site. An extra disk in site A does not give a new site. *)
Definition sites := map by_members [[0;1]; [2]; [3]].
Definition shared_root := Dep 1 [Target 0 0; Target 0 2].
Definition scratch := View [] [Dep 1 [Target 0 1]].
Definition protected_volume := View sites [Dep 2 [Target 0 0; Target 1 2; Target 2 3]].

Example scratch_loss_does_not_invalidate_volume :
  jointly_covered [shared_root] [scratch; protected_volume] = true /\
  complete (own scratch) (by_members [0;1]) = false.
Proof. split; reflexivity. Qed.

Example two_disks_in_one_site_do_not_protect_the_selector :
  jointly_covered [Dep 1 [Target 0 0; Target 0 1]] [scratch; protected_volume] = false.
Proof. reflexivity. Qed.

Example a_retained_snapshot_prevents_premature_downgrade :
  let weaker := [Dep 1 [Target 0 1]] in
  jointly_covered weaker [scratch] = true /\
  jointly_covered weaker [scratch; View sites [shared_root]] = false.
Proof. split; reflexivity. Qed.

Print Assumptions exact_shared_obligations.
Print Assumptions combine_groups.
