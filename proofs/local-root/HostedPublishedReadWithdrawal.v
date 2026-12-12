(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* The model separates the open descriptor and the reply registration
   from transport custody. Clearing authorization does not retire a pin. *)
Record authority := {
  descriptor : option (nat * nat);
  reply : option nat;
  pinned : bool;
}.

Definition matches (a : authority) (handle generation : nat) : bool :=
  match a.(descriptor) with
  | Some (h, g) => (h =? handle) && (g =? generation)
  | None => false
  end.

Definition withdraw (a : authority) :=
  {| descriptor := None; reply := None; pinned := a.(pinned) |}.

Definition publish (a : authority) (handle generation : nat) :=
  {| descriptor := Some (handle, generation); reply := a.(reply); pinned := a.(pinned) |}.

Theorem withdrawal_revokes_admission_and_reply : forall a h g,
  matches (withdraw a) h g = false /\ (withdraw a).(reply) = None.
Proof. intros; split; reflexivity. Qed.

Theorem withdrawal_keeps_custody : forall a, (withdraw a).(pinned) = a.(pinned).
Proof. reflexivity. Qed.

Theorem fresh_open_does_not_restore_old_reply : forall a h g,
  (publish (withdraw a) h g).(reply) = None.
Proof. reflexivity. Qed.

Theorem fresh_open_does_not_restore_old_handle : forall a old new g old_g,
  new <> old -> matches (publish (withdraw a) new g) old old_g = false.
Proof. intros a old new g old_g distinct. unfold matches, publish. simpl.
  apply Nat.eqb_neq in distinct. now rewrite distinct. Qed.

Print Assumptions withdrawal_revokes_admission_and_reply.
Print Assumptions withdrawal_keeps_custody.
Print Assumptions fresh_open_does_not_restore_old_reply.
Print Assumptions fresh_open_does_not_restore_old_handle.
