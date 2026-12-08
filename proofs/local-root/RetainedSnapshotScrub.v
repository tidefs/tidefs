(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

(* The live owner serializes the request with deletion/publication. Scope and
   retention checks resolve the exact source's catalog and pinned root before
   the filesystem runs the authenticated transaction and payload verifier. *)
Inductive Report := Failed | Verified (transaction : nat).

Definition scrub (mounted_source exact_source : nat) (retained : option nat)
    (verify : nat -> bool) : Report :=
  if mounted_source =? exact_source then
    match retained with
    | Some root => if verify root then Verified root else Failed
    | None => Failed
    end
  else Failed.

Theorem pass_requires_the_exact_retained_root : forall mounted source retained verify root,
  scrub mounted source retained verify = Verified root ->
  mounted = source /\ retained = Some root /\ verify root = true.
Proof.
  intros mounted source [candidate|] verify root H; unfold scrub in H;
    destruct (mounted =? source) eqn:E; try discriminate.
  destruct (verify candidate) eqn:V; try discriminate.
  inversion H; subst. now apply Nat.eqb_eq in E.
Qed.

Theorem damaged_retained_root_never_falls_back_to_live : forall source old live verify,
  verify old = false -> verify live = true ->
  scrub source source (Some old) verify = Failed.
Proof. intros. unfold scrub. now rewrite Nat.eqb_refl, H. Qed.

Theorem scrub_cannot_change_published_state : forall (state : nat) mounted source retained verify,
  snd (scrub mounted source retained verify, state) = state.
Proof. reflexivity. Qed.

Print Assumptions pass_requires_the_exact_retained_root.
Print Assumptions damaged_retained_root_never_falls_back_to_live.
Print Assumptions scrub_cannot_change_published_state.

(* Volume verification keeps the captured immutable root pinned even if its
   catalog entry changes. The owner selects and authenticates a bounded
   radix node or leaf at a time; a batch never substitutes the live root.
   The node/leaf walk supplies all references, including distinct payload
   identities in each sparse leaf. Exact receipt/digest checks implement
   [verify]; the theorem does not prove the allocator or decoder. *)
From Coq Require Import List.
Import ListNotations.
Section VolumeWalk.
  Variable reachable : nat -> list nat.
  Variable verify : nat -> nat -> bool.
  Definition complete_volume_scrub (captured : nat) : Report :=
    if forallb (verify captured) (reachable captured)
    then Verified captured else Failed.

  Theorem verified_volume_snapshot_requires_all_captured_objects captured reported :
    complete_volume_scrub captured = Verified reported ->
    reported = captured /\ forall object,
      In object (reachable captured) -> verify captured object = true.
  Proof.
    unfold complete_volume_scrub.
    destruct (forallb (verify captured) (reachable captured)) eqn:H; try discriminate.
    intros E. inversion E; subst. split; auto. exact (proj1 (forallb_forall _ _) H).
  Qed.

  Theorem damaged_retained_object_cannot_report_success captured object :
    In object (reachable captured) -> verify captured object = false ->
    complete_volume_scrub captured = Failed.
  Proof.
    intros Hin Hbad. unfold complete_volume_scrub.
    destruct (forallb (verify captured) (reachable captured)) eqn:H; auto.
    pose proof (proj1 (forallb_forall _ _) H object Hin). congruence.
  Qed.

  (* Reclaim excludes roots still in the pin set even after unlink or rollback. *)
  Definition reclaimable (selected pins : list nat) (root : nat) : bool :=
    negb (existsb (Nat.eqb root) (selected ++ pins)).

  Theorem volume_scrub_pin_excludes_reclaim selected pins captured :
    In captured pins -> reclaimable selected pins captured = false.
  Proof.
    intros Hin. unfold reclaimable.
    assert (existsb (Nat.eqb captured) (selected ++ pins) = true) as H.
    { apply existsb_exists. exists captured. split.
      - apply in_or_app. now right.
      - apply Nat.eqb_refl. }
    now rewrite H.
  Qed.
End VolumeWalk.

Print Assumptions verified_volume_snapshot_requires_all_captured_objects.
Print Assumptions damaged_retained_object_cannot_report_success.
Print Assumptions volume_scrub_pin_excludes_reclaim.
