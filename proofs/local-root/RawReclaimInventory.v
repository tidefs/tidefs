(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Only explicitly classified, current-value-only metadata may omit older
   versions: reclaim rows with settled authority and the local commit-group
   anchor with a current value. Other families can be selected by filesystem
   recovery or Pool member repair. Exact pins and pending reclaim authorities
   override the family rule. The selector protocol is abstracted by the set
   of images still admissible after interruption, not the contents of volatile
   memory. The durable predecessor replay and I/O checks are assumptions. *)
Record allocation := {
  birth : nat;
  current_value_only : bool;
  current : bool;
  held : bool;
}.
Definition retained r := negb (current_value_only r && negb (current r) && negb (held r)).
Definition project image := filter retained image.

Lemma omitted_is_unheld_superseded_metadata image r :
  In r image -> ~ In r (project image) ->
  current_value_only r = true /\ current r = false /\ held r = false.
Proof.
  intros H No. unfold project in No.
  assert (R : retained r = false).
  { destruct (retained r) eqn:E; auto. exfalso. apply No. now apply filter_In. }
  unfold retained in R. destruct (current_value_only r), (current r), (held r); easy.
Qed.

Theorem projected_current_lookup image r :
  In r (project image) /\ current r = true <-> In r image /\ current r = true.
Proof.
  unfold project. rewrite filter_In. split; [tauto|].
  intros [H C]; repeat split; auto. unfold retained. rewrite C. now destruct (current_value_only r).
Qed.

Inductive publication := Prepared | OneSelector | BothSelectors.
Definition recoverable phase image :=
  match phase with
  | Prepared => [image]
  | OneSelector => [image; project image]
  | BothSelectors => [project image]
  end.
Definition running phase image :=
  match phase with BothSelectors => project image | _ => image end.

Theorem exact_reader_survives_each_cut phase image r :
  In r image -> (held r = true \/ current r = true \/ current_value_only r = false) ->
  forall choice, In choice (recoverable phase image) -> In r choice.
Proof.
  intros H P choice C.
  assert (K : In r (project image)).
  { unfold project. apply filter_In. split; auto. unfold retained.
    destruct P as [P|[P|P]]; rewrite P; now destruct (current_value_only r), (current r). }
  destruct phase; simpl in C; intuition congruence.
Qed.

Theorem installed_omission_requires_both phase image r :
  In r image -> ~ In r (running phase image) -> phase = BothSelectors.
Proof. destruct phase; simpl; tauto. Qed.

Theorem projection_does_not_authorize_reusing_a_birth image floor r :
  Forall (fun old => birth old < floor) image -> In r (project image) -> birth r < floor.
Proof.
  intros F H. unfold project in H. apply filter_In in H as [I _].
  now apply Forall_forall with (x := r) in F.
Qed.

(* Before the successor Pool root is selected the predecessor key is
   current. After selection it can still be a snapshot source. Candidate
   discovery (including a durable queue written before selection) supplies
   neither fact; the consumer subtracts all exact selected root edges. *)
Definition may_omit_semantic_root (candidate current snapshot_source : bool) :=
  candidate && negb current && negb snapshot_source.

Theorem semantic_root_omission_excludes_current_and_snapshot candidate current snapshot :
  may_omit_semantic_root candidate current snapshot = true ->
  candidate = true /\ current = false /\ snapshot = false.
Proof. now destruct candidate, current, snapshot. Qed.

Theorem same_durable_candidate_is_safe_across_publication chosen snapshot :
  let current := negb chosen in
  (chosen = false \/ snapshot = true) ->
  may_omit_semantic_root true current snapshot = false.
Proof. simpl. destruct chosen, snapshot; intuition discriminate. Qed.

Print Assumptions semantic_root_omission_excludes_current_and_snapshot.
Print Assumptions same_durable_candidate_is_safe_across_publication.
