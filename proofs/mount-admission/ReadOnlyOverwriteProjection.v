(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

Section OverwriteProjection.
Context {Position Byte Member : Type}.
(* A position identifies both the inode and the offset. The admitted patch
   domain is wholly contained in previously allocated file bytes. The domain,
   exact committed root and versions, and every payload are validated before
   a prefix is exposed. None represents any failed validation. *)
Definition Patch := Position -> option Byte.
Definition View := Position -> Byte.
Variable allocated : Position -> bool.
Definition bounded (p : Patch) :=
  forall key byte, p key = Some byte -> allocated key = true.

Definition merge (earlier later : Patch) : Patch :=
  fun key => match later key with
             | Some byte => Some byte
             | None => earlier key
             end.
Definition empty : Patch := fun _ => None.
Definition serve (base : View) (patch : Patch) : View :=
  fun key => match patch key with
             | Some byte => byte
             | None => base key
             end.
Definition overlay (prefix : list Patch) : Patch :=
  fold_left merge prefix empty.
Definition mount (member : Member) (base : View) (validated : option (list Patch))
  : Member * option View :=
  (member, option_map (fun prefix => serve base (overlay prefix)) validated).

Lemma replay_at_key prefix (r s : View) key :
  r key = s key -> fold_left serve prefix r key = fold_left serve prefix s key.
Proof.
  revert r s. induction prefix as [|p tail IH]; simpl; intros r s same; auto.
  apply IH. unfold serve. now destruct (p key).
Qed.

Lemma fold_serve prefix patch base key :
  serve base (fold_left merge prefix patch) key =
  fold_left serve prefix (serve base patch) key.
Proof.
  revert patch. induction prefix as [|p tail IH]; intros patch; simpl; auto.
  rewrite IH. apply replay_at_key. unfold serve, merge. now destruct (p key).
Qed.

Theorem admitted_read_matches_ordered_replay member base prefix key :
  option_map (fun view => view key) (snd (mount member base (Some prefix))) =
  Some (fold_left serve prefix base key).
Proof. change (Some (serve base (overlay prefix) key) = Some (fold_left serve prefix base key)). unfold overlay. now rewrite fold_serve. Qed.

Theorem latest_covering_byte base prefix last key byte :
  last key = Some byte -> serve base (overlay (prefix ++ [last])) key = byte.
Proof. intros latest. unfold overlay; rewrite fold_left_app. simpl. unfold serve, merge. now rewrite latest. Qed.

Lemma fold_outside prefix patch key :
  (forall p, In p prefix -> bounded p) -> allocated key = false ->
  fold_left merge prefix patch key = patch key.
Proof.
  intros all outside. revert patch. induction prefix as [|p tail IH]; intros patch; simpl; auto.
  rewrite IH.
  - unfold merge. destruct (p key) as [byte|] eqn:E; auto.
    specialize (all p (or_introl eq_refl) key byte E). congruence.
  - intros q inside. apply all. now right.
Qed.

Theorem unchanged_outside_allocated_bytes base prefix key :
  (forall p, In p prefix -> bounded p) -> allocated key = false ->
  serve base (overlay prefix) key = base key.
Proof. intros all outside. unfold serve, overlay. rewrite fold_outside by assumption. reflexivity. Qed.

Theorem mount_never_changes_medium member base validated :
  fst (mount member base validated) = member.
Proof. reflexivity. Qed.

Theorem invalid_prefix_never_exposes_committed_bytes member base :
  snd (mount member base None) = None.
Proof. reflexivity. Qed.
End OverwriteProjection.

Print Assumptions admitted_read_matches_ordered_replay.
Print Assumptions latest_covering_byte.
Print Assumptions unchanged_outside_allocated_bytes.
Print Assumptions mount_never_changes_medium.
Print Assumptions invalid_prefix_never_exposes_committed_bytes.

Section CoveredOverwriteObservation.
Context {Position Byte Member : Type}.
Variable equal_byte : Byte -> Byte -> bool.
Hypothesis equality_reflects : forall a b, equal_byte a b = true <-> a = b.

(* The verified, finite final patch keeps only the last byte for each
   position. Enumeration completeness is a premise on the decoder; neither
   a root generation nor a written-but-unselected root proves coverage. *)
Definition covered (selected : Position -> Byte) (final : list (Position * Byte)) :=
  forallb (fun row => equal_byte (selected (fst row)) (snd row)) final.

Definition mount_covered (member : Member) (selected : Position -> Byte)
    (final : list (Position * Byte)) (admissible : bool) : Member * option (Position -> Byte) :=
  (member, if andb admissible (covered selected final) then Some selected else None).

Theorem admitted_covered_mount_serves_every_final_byte member selected final admitted view :
  snd (mount_covered member selected final admitted) = Some view ->
  forall pos byte, In (pos, byte) final -> view pos = byte.
Proof.
  unfold mount_covered. simpl.
  destruct admitted; simpl; try discriminate.
  destruct (covered selected final) eqn:valid; try discriminate.
  intros accepted pos byte member_of. injection accepted as <-.
  unfold covered in valid. apply forallb_forall with (x := (pos, byte)) in valid; auto.
  now apply equality_reflects in valid.
Qed.

Theorem different_final_byte_refuses_mount member selected final admitted pos byte :
  In (pos, byte) final -> selected pos <> byte ->
  snd (mount_covered member selected final admitted) = None.
Proof.
  intros present different. unfold mount_covered. simpl.
  destruct admitted; simpl; auto.
  destruct (covered selected final) eqn:valid; auto.
  unfold covered in valid. apply forallb_forall with (x := (pos, byte)) in valid; auto.
  now apply equality_reflects in valid.
Qed.

Theorem covered_admission_never_changes_medium member selected final admitted :
  fst (mount_covered member selected final admitted) = member.
Proof. reflexivity. Qed.
End CoveredOverwriteObservation.

Print Assumptions admitted_covered_mount_serves_every_final_byte.
Print Assumptions different_final_byte_refuses_mount.
Print Assumptions covered_admission_never_changes_medium.
