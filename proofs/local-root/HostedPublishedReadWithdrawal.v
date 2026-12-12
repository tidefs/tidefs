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

(* Renew the same binding only after checking owner and clean inode
   identity. Each SETATTR pass withdraws before it can renew. *)
Definition refresh (a : authority) (unchanged live source_ok : bool) :=
  let cleared := withdraw a in
  if unchanged && live && source_ok then
    match a.(descriptor) with
    | Some (h, g) => publish cleared h g
    | None => cleared
    end
  else cleared.

Theorem double_refresh_keeps_only_descriptor : forall a h g,
  a.(descriptor) = Some (h, g) ->
  let final := refresh (refresh a true true true) true true true in
  matches final h g = true /\ final.(reply) = None /\ final.(pinned) = a.(pinned).
Proof. intros a h g known. unfold refresh; rewrite known. simpl.
  unfold matches; simpl. now rewrite !Nat.eqb_refl. Qed.

Theorem refused_refresh_does_not_restore_descriptor : forall a unchanged live source_ok,
  unchanged && live && source_ok = false ->
  (refresh a unchanged live source_ok).(descriptor) = None.
Proof. intros a unchanged live source_ok blocked. unfold refresh. now rewrite blocked. Qed.

Print Assumptions withdrawal_revokes_admission_and_reply.
Print Assumptions withdrawal_keeps_custody.
Print Assumptions fresh_open_does_not_restore_old_reply.
Print Assumptions fresh_open_does_not_restore_old_handle.
Print Assumptions double_refresh_keeps_only_descriptor.
Print Assumptions refused_refresh_does_not_restore_descriptor.
