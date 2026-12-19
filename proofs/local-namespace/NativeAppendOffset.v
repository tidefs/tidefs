(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Linux resolves the per-call flags before write_iter. The inode lock
   covers EOF selection, verified publication and the inode size update.
   Alias names and identity are read from the one selected root. *)
Record File := file { ino : nat; aliases : list nat; bytes : list nat }.
Definition offset (append : bool) (old : File) (requested : nat) :=
  if append then length (bytes old) else requested.
Definition count (allowed bound : nat) (input : list nat) :=
  Nat.min (Nat.min allowed bound) (length input).
Definition publish (ready exact : bool) (f : File) (start n : nat) (input : list nat) :=
  if ready && exact && (start =? length (bytes f)) && (0 <? n) then
    Some (file (ino f) (aliases f) (bytes f ++ firstn n input), start + n)
  else None.
Definition description (positional : bool) old (result : option (File * nat)) :=
  match result with Some (_, endpos) => if positional then old else endpos | None => old end.

Theorem noappend_keeps_explicit_offset f pos : offset false f pos = pos.
Proof. reflexivity. Qed.

Theorem append_advances_only_by_accepted_prefix ready exact f pos allowed bound input next ending :
  publish ready exact f (offset true f pos) (count allowed bound input) input = Some (next, ending) ->
  ready = true /\ exact = true /\ ino next = ino f /\ aliases next = aliases f /\
  bytes next = bytes f ++ firstn (count allowed bound input) input /\
  ending = length (bytes next) /\ ending <= length (bytes f) + allowed.
Proof.
  unfold publish, offset. rewrite Nat.eqb_refl, andb_true_r.
  destruct ready, exact; simpl; try discriminate.
  destruct (0 <? count allowed bound input); [|discriminate].
  intros E. inversion E; subst. simpl. repeat split; try reflexivity.
  - rewrite app_length, firstn_length, Nat.min_l; [reflexivity|].
    unfold count. apply Nat.le_min_r.
  - unfold count. pose proof (Nat.le_min_l (Nat.min allowed bound) (length input)).
    pose proof (Nat.le_min_l allowed bound). lia.
Qed.

Theorem serialized_alias_appends f a b first second stop1 stop2 :
  publish true true f (offset true f 0) (length a) a = Some (first, stop1) ->
  publish true true first (offset true first 0) (length b) b = Some (second, stop2) ->
  ino second = ino f /\ aliases second = aliases f /\ bytes second = bytes f ++ a ++ b.
Proof.
  unfold publish, offset. repeat rewrite Nat.eqb_refl. simpl.
  destruct (0 <? length a), (0 <? length b); try discriminate.
  intros E F. inversion E; inversion F; subst. simpl.
  rewrite !firstn_all, app_assoc. auto.
Qed.

Theorem failed_selection_keeps_descriptor ready f pos n input :
  publish ready false f (offset true f pos) n input = None /\
  description false pos (publish ready false f (offset true f pos) n input) = pos.
Proof. destruct ready; reflexivity || (split; reflexivity). Qed.

Theorem positional_success_keeps_descriptor f pos ending :
  description true pos (Some (f, ending)) = pos.
Proof. reflexivity. Qed.

Print Assumptions noappend_keeps_explicit_offset.
Print Assumptions append_advances_only_by_accepted_prefix.
Print Assumptions serialized_alias_appends.
Print Assumptions failed_selection_keeps_descriptor.
Print Assumptions positional_success_keeps_descriptor.
