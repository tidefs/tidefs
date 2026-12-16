(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

Section Frame.
Context {Byte : Type}.
Variable verify : list Byte -> option (list Byte).

Inductive Transfer :=
| Failed (prefix : list Byte)
| Complete (frame : list Byte).

(* A lower error or short transfer may leave an old suffix in memory. *)
Definition overwritten (old : list Byte) (transfer : Transfer) :=
  match transfer with
  | Failed prefix => prefix ++ skipn (length prefix) old
  | Complete frame => frame
  end.

Definition select (size : nat) (old : list Byte) (transfer : Transfer) :=
  match transfer with
  | Complete frame =>
      if length frame =? size then verify (overwritten old transfer) else None
  | Failed _ => None
  end.

Theorem no_stale_workspace_bytes size old transfer result :
  select size old transfer = Some result ->
  exists frame, transfer = Complete frame /\ length frame = size /\ verify frame = Some result.
Proof.
  destruct transfer as [prefix|frame]; [discriminate|].
  simpl. destruct (length frame =? size) eqn:E; [|discriminate].
  apply Nat.eqb_eq in E. intros H. now exists frame.
Qed.

Theorem fresh_workspace_equivalence size old transfer :
  select size old transfer = select size [] transfer.
Proof. now destruct transfer. Qed.

Theorem failed_prefix_never_visible size old prefix :
  select size old (Failed prefix) = None.
Proof. reflexivity. Qed.
End Frame.

Definition workspace_size (frames : list nat) := fold_right Nat.max 0 frames.

Theorem workspace_covers_selected_frame size frames :
  In size frames -> size <= workspace_size frames.
Proof.
  induction frames as [|first more IH]; simpl; [tauto|].
  intros [<-|H].
  - apply Nat.le_max_l.
  - apply IH in H. eapply Nat.le_trans; [eassumption|apply Nat.le_max_r].
Qed.

Theorem workspace_is_bounded limit frames :
  Forall (fun size => size <= limit) frames -> workspace_size frames <= limit.
Proof.
  intros H. induction H; simpl; [lia|]. now apply Nat.max_lub.
Qed.

Print Assumptions no_stale_workspace_bytes.
Print Assumptions fresh_workspace_equivalence.
Print Assumptions failed_prefix_never_visible.
Print Assumptions workspace_covers_selected_frame.
Print Assumptions workspace_is_bounded.
