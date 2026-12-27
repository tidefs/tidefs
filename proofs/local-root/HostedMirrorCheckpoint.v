(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* The provider implements exact bytes, scope, sync, witness and receipt
   readback. The Pool owns the same complete roster and selector turn as the
   synchronous inventory-owned mirror publisher. This model does not model
   media effects, membership changes or cold recovery of a split selector. *)
Inductive phase := PrepareLeft | PrepareRight | SelectLeft | SelectRight | Join | Done | Fenced.

Definition admit complete settled inventory_owns same_epoch funded : option phase :=
  if complete && settled && inventory_owns && same_epoch && funded
  then Some PrepareLeft else None.

Definition advance (p : phase) (exact : bool) : phase :=
  if exact then
    match p with
    | PrepareLeft => PrepareRight | PrepareRight => SelectLeft
    | SelectLeft => SelectRight | SelectRight => Join | Join => Done
    | Done => Done | Fenced => Fenced
    end
  else Fenced.

Definition acknowledge p := match p with Done => true | _ => false end.
Definition select_next p := match p with SelectLeft | SelectRight => true | _ => false end.
Definition retain_predecessor {A} (history : list A) (_ : phase) := history.

Theorem mirror_hosted_requires_inventory_ownership roster settled epoch funded :
  admit roster settled false epoch funded = None.
Proof. unfold admit. destruct roster, settled; reflexivity. Qed.

Theorem mirror_hosted_requires_both_prepares :
  select_next PrepareLeft = false /\ select_next PrepareRight = false /\
  advance (advance PrepareLeft true) true = SelectLeft.
Proof. repeat split; reflexivity. Qed.

Theorem mirror_hosted_no_early_acknowledgement p :
  acknowledge (advance p true) = true -> p = Join \/ p = Done.
Proof. destruct p; simpl; intros H; try discriminate; auto. Qed.

Theorem mirror_hosted_any_failed_attempt_fences p :
  advance p false = Fenced /\ advance (advance p false) true = Fenced.
Proof. split; reflexivity. Qed.

Theorem mirror_hosted_does_not_authorize_reuse {A} (history : list A) p :
  retain_predecessor history p = history.
Proof. reflexivity. Qed.
