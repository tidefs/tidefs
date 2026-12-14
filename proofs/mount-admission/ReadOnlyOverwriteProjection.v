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
