(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* All pending writes bind to the same committed root and share one target
   generation. New ranges extend the published prefix in submission order.
   The mounted overlay looks newest first; cold replay folds oldest first. *)
From Stdlib Require Import Arith List.
Import ListNotations.
Section Ranges.
Context {Byte : Type}.
Definition Image := nat -> Byte.
Definition Patch := nat -> option Byte.
Definition overlay (im : Image) (patch : Patch) : Image :=
  fun pos => match patch pos with Some b => b | None => im pos end.
Fixpoint read_newest (im : Image) (patches : list Patch) (pos : nat) : Byte :=
  match patches with
  | [] => im pos
  | patch :: rest => match patch pos with Some b => b | None => read_newest im rest pos end
  end.
Definition replay (im : Image) (patches : list Patch) : Image := fold_left overlay patches im.

Theorem mounted_overlay_matches_replay im writes pos :
  read_newest im (rev writes) pos = replay im writes pos.
Proof.
  induction writes using rev_ind; [reflexivity|].
  unfold replay in *. rewrite rev_app_distr, fold_left_app. simpl.
  unfold overlay. destruct (x pos); [reflexivity|assumption].
Qed.

Theorem unselected_entry_preserves_acknowledged_prefix im writes x pos :
  replay im (firstn (length writes) (writes ++ [x])) pos = read_newest im (rev writes) pos.
Proof.
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl.
  rewrite app_nil_r. symmetry. apply mounted_overlay_matches_replay.
Qed.

Theorem later_acknowledged_write_wins im writes x pos b :
  x pos = Some b -> replay im (writes ++ [x]) pos = b.
Proof. unfold replay. rewrite fold_left_app. simpl. unfold overlay. now intros ->. Qed.
End Ranges.

(* Because the old filesystem root does not move while this owner holds
   the member, all entries have the same planned generation. Its single
   transition covers each inode from that inode's committed data version. *)
Theorem shared_replay_generation_advances (root max_inode inode : nat) :
  inode <= max_inode -> root < S (Nat.max root max_inode) /\ inode < S (Nat.max root max_inode).
Proof.
  intros H; split.
  - apply Nat.lt_succ_r, Nat.le_max_l.
  - apply Nat.lt_succ_r. eapply Nat.le_trans; [exact H|apply Nat.le_max_r].
Qed.

Print Assumptions mounted_overlay_matches_replay.
Print Assumptions unselected_entry_preserves_acknowledged_prefix.
Print Assumptions later_acknowledged_write_wins.
Print Assumptions shared_replay_generation_advances.
