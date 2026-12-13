(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One session slot holding a kernel write, not a dirty inode. A successful
   close decision comes only from the caller of this model. *)
Inductive close_result := Holding | Passed | Failed.
Inductive decision := Keep | Refuse | Dispatch.

Record ticket := { inode : nat; handle : nat; generation : nat }.
Definition same (a b : ticket) :=
  (inode a =? inode b) && (handle a =? handle b) && (generation a =? generation b).

Definition offer (slot : option ticket) (incoming : ticket) :=
  match slot with None => Some incoming | Some _ => slot end.

Definition next (closed : close_result) (parked live : ticket) (aborted : bool) :=
  match closed with
  | Holding => Keep
  | Failed => Refuse
  | Passed => if same parked live && negb aborted then Dispatch else Refuse
  end.

Theorem full_slot_keeps_original parked other :
  offer (Some parked) other = Some parked.
Proof. reflexivity. Qed.

Theorem hold_cannot_dispatch parked live aborted :
  next Holding parked live aborted = Keep.
Proof. reflexivity. Qed.

Theorem dispatch_needs_success_and_live_binding closed parked live aborted :
  next closed parked live aborted = Dispatch ->
  closed = Passed /\ parked = live /\ aborted = false.
Proof.
  destruct closed; simpl; try discriminate.
  destruct (same parked live && negb aborted) eqn:E; [|discriminate].
  intros _. apply andb_true_iff in E as [S A].
  apply negb_true_iff in A.
  destruct parked, live. unfold same in S; simpl in S.
  apply andb_true_iff in S as [S G].
  apply andb_true_iff in S as [I H].
  apply Nat.eqb_eq in I, H, G. now subst.
Qed.

Theorem no_dispatch_after_abort closed parked live :
  next closed parked live true <> Dispatch.
Proof. destruct closed; simpl; try discriminate. now rewrite andb_false_r. Qed.

Print Assumptions full_slot_keeps_original.
Print Assumptions hold_cannot_dispatch.
Print Assumptions dispatch_needs_success_and_live_binding.
Print Assumptions no_dispatch_after_abort.
