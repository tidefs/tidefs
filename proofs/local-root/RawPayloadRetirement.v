(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One key on one member. Birth identifies one exact prior value, not its
   byte address. Filesystem reachability and a committed Pool delete must
   authorize the record; authentication and selection barriers are trusted. *)
Record lifetime := { birth : nat; retired : bool }.
Definition retire (current : option nat) (v : lifetime) :=
  match current with
  | Some n => if Nat.eqb n (birth v) then {| birth := n; retired := true |} else v
  | None => v
  end.
Definition retained (held : nat -> bool) (v : lifetime) := held (birth v) || negb (retired v).

Theorem no_tombstone_no_retirement : forall v, retire None v = v.
Proof. reflexivity. Qed.

Theorem retirement_targets_only_predelete_current : forall current v,
  current <> Some (birth v) -> retire current v = v.
Proof.
  intros [n|] v H; simpl; auto.
  destruct (Nat.eqb n (birth v)) eqn:E; auto.
  apply Nat.eqb_eq in E. subst n. contradiction.
Qed.

Theorem projection_preserves_all_held : forall held history v,
  In v history -> held (birth v) = true -> In v (filter (retained held) history).
Proof. intros held h v InH Held. apply filter_In. split; auto. unfold retained. now rewrite Held. Qed.

Theorem ordinary_tombstone_supplies_no_omission : forall held history v,
  In v history -> retired v = false -> In v (filter (retained held) history).
Proof. intros held h v InH Live. apply filter_In. split; auto. unfold retained. rewrite Live. apply orb_true_r. Qed.

Theorem deleted_birth_cannot_omit_later_put : forall held old new,
  old < new -> retained held (retire (Some old) {| birth := new; retired := false |}) = true.
Proof.
  intros held old new Lt. rewrite retirement_targets_only_predelete_current.
  - simpl. apply orb_true_r.
  - simpl. intros H. injection H. lia.
Qed.
