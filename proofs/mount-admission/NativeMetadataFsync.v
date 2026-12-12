(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Section FileSync.
Context {Bytes Time : Type}.
Variable apply : Bytes -> Bytes -> Bytes.

Record Inode := inode {
  number : nat;
  data : Bytes;
  accessed : Time;
  modified : Time;
  changed : Time;
  born : Time
}.
Record Write := write { target : nat; patch : Bytes; stamp : Time }.

Definition update (base : Inode) (w : Write) : Inode :=
  inode (number base) (apply (data base) (patch w))
        (accessed base) (stamp w) (stamp w) (born base).
Definition fold_file (prefix : list Write) (base : Inode) : Inode :=
  fold_left update prefix base.

(* The adapter restricts this fold to checked selected intents of the
   existing inode. Full sync of a nonempty prefix uses the inode of the
   final write, not the greatest clock value. Range-only recovery has no
   full-sync acknowledgment. The publisher and readmission are assumed to
   select exactly the bytes they checked; this is not a media model. *)
Theorem newest_write_owns_times prefix base last :
  modified (fold_file (prefix ++ [last]) base) = stamp last /\
  changed (fold_file (prefix ++ [last]) base) = stamp last.
Proof. unfold fold_file. rewrite fold_left_app. simpl. auto. Qed.

Theorem write_fold_preserves_other_times_and_identity prefix base :
  number (fold_file prefix base) = number base /\
  accessed (fold_file prefix base) = accessed base /\
  born (fold_file prefix base) = born base.
Proof.
  revert base. induction prefix as [|w rest IH]; intros base; simpl; auto.
  specialize (IH (update base w)). exact IH.
Qed.

Variable base : Inode.
Variable selected : list Write.
Definition may_fold (n : nat) : bool :=
  match selected with
  | [] => false
  | _ => forallb (fun w => target w =? n) selected
  end.

Theorem foreign_entry_cannot_be_folded n w :
  In w selected -> target w <> n -> may_fold n = false.
Proof.
  unfold may_fold. destruct selected as [|x xs]; simpl; [tauto|].
  intros Hin Hne. destruct (Nat.eqb (target x) n && forallb (fun w => target w =? n) xs) eqn:E; auto.
  change (forallb (fun w => target w =? n) (x :: xs) = true) in E.
  apply forallb_forall with (x := w) in E; auto.
  apply Nat.eqb_eq in E; contradiction.
Qed.

Inductive Phase := Pending | Prepared | Sealed | Reattached | Fenced.
Inductive Step : Phase -> Phase -> Prop :=
| prepare : may_fold (number base) = true -> Step Pending Prepared
| fail_before_write : Step Pending Pending
| select : Step Prepared Sealed
| readmit : Step Sealed Reattached
| fail_publication : Step Prepared Fenced
| fail_readmission : Step Sealed Fenced.
Definition acknowledges (p : Phase) : bool :=
  match p with Reattached => true | _ => false end.
Definition selectable (p : Phase) : list Inode :=
  match p with
  | Pending | Prepared => [base]
  | Sealed | Reattached => [fold_file selected base]
  | Fenced => [base; fold_file selected base]
  end.

Theorem full_sync_ack_has_exact_data_and_times p q :
  Step p q -> acknowledges q = true ->
  p = Sealed /\ selectable q = [fold_file selected base].
Proof. intros H. destruct H; simpl; intros E; try discriminate; auto. Qed.

Theorem fence_never_acknowledges_full_sync : acknowledges Fenced = false.
Proof. reflexivity. Qed.
End FileSync.

Print Assumptions newest_write_owns_times.
Print Assumptions write_fold_preserves_other_times_and_identity.
Print Assumptions foreign_entry_cannot_be_folded.
Print Assumptions full_sync_ack_has_exact_data_and_times.
Print Assumptions fence_never_acknowledges_full_sync.
