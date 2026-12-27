(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

Inductive phase := Canonical | Marker | Receipt | Complete | Fenced.
Inductive edge : phase -> phase -> Prop :=
| marker_verified : edge Canonical Marker
| receipt_verified : edge Marker Receipt
| exact_full : edge Receipt Complete
| failed p : edge p Fenced.

Definition may_ack p same_stamp current fresh :=
  match p with Complete => same_stamp && current && fresh | _ => false end.

Theorem no_early_ack p s c f : may_ack p s c f = true -> p = Complete.
Proof. destruct p; cbn; congruence. Qed.

Theorem no_receipt_before_marker p : edge p Receipt -> p = Marker.
Proof. intro H. inversion H. reflexivity. Qed.

Theorem no_complete_before_receipt p : edge p Complete -> p = Receipt.
Proof. intro H. inversion H. reflexivity. Qed.

(* HELD blocks ordinary installs and the follower gate requires WORK.
   Reusing the stamp without WORK leaves the already paid WRITE intact. *)
Definition grants_follower held work := held && work.
Theorem held_suffix_admits_no_new_follower : grants_follower true false = false.
Proof. reflexivity. Qed.

Print Assumptions no_early_ack.
Print Assumptions no_receipt_before_marker.
Print Assumptions no_complete_before_receipt.
Print Assumptions held_suffix_admits_no_new_follower.

(* A selected zero-link inode, not a derivative orphan log, requires
   cleanup. A raw write without its placement receipt is not a Pool
   object. Its presence does not issue a deletion ticket. *)
Module DerivativeRecovery.
Definition reconcile (selected_zero_link : bool) (_ : phase) := selected_zero_link.
Definition delete_receipted (empty verified_pair : bool) := empty && verified_pair.
Theorem selected_reconciled_without_receipt p :
  reconcile true p = true /\ delete_receipted true false = false.
Proof. split; reflexivity. Qed.
Theorem deletion_requires_pair empty verified :
  delete_receipted empty verified = true -> empty = true /\ verified = true.
Proof. apply andb_true_iff. Qed.
Theorem no_marker_authority p : reconcile false p = false.
Proof. reflexivity. Qed.
End DerivativeRecovery.

(* The hosted singleton may have completed only the first of its two
   derivative appends. Abort just that exact unpublished tail. No receipt
   deletion, history search or authority over inode state is involved. *)
Module AbortMarker.
Definition may_abort (selected final_frame bytes_match zero_links receipt : bool) :=
  selected && final_frame && bytes_match && zero_links && negb receipt.
Theorem abort_only_unpublished a b c d e : may_abort a b c d e = true ->
  a = true /\ b = true /\ c = true /\ d = true /\ e = false.
Proof. destruct a,b,c,d,e; simpl; intros; try discriminate; auto. Qed.
Theorem crash_before_inode_cleanup has_tail :
  may_abort true has_tail true true false = has_tail /\
  DerivativeRecovery.reconcile true Marker = true.
Proof. destruct has_tail; split; reflexivity. Qed.
End AbortMarker.
