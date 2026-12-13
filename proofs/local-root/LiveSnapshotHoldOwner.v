(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.PeanoNat.
Import ListNotations.

(* Discovery supplies the distinct reachable UUIDs of the requested name.
   A hold request, including an inspection, carries the resolved UUID. *)
Inductive HoldOperation := Hold | Release | InspectHolds.

Definition hold_request {Uuid : Type} (op : HoldOperation) (owners : list Uuid)
    : option (Uuid * HoldOperation) :=
  match owners with
  | [owner] => Some (owner, op)
  | _ => None
  end.

Theorem snapshot_hold_requires_unique_owner {Uuid : Type} (owners : list Uuid) op owner :
  hold_request op owners = Some (owner, op) -> owners = [owner].
Proof. destruct owners as [|first [|second rest]]; cbn; congruence. Qed.

Theorem ambiguous_snapshot_hold_never_sends {Uuid : Type} (first second : Uuid) rest op :
  hold_request op (first :: second :: rest) = None.
Proof. reflexivity. Qed.

(* A qualified request may act only if the mounted engine still has the
   catalog identity resolved for its source. There is no primary fallback. *)
Definition qualified_hold_request (op : HoldOperation) (source : option nat) (mounted : nat) :=
  match source with
  | Some requested => if Nat.eqb requested mounted then Some (mounted, op) else None
  | None => None
  end.

Theorem qualified_hold_requires_exact_mount op source mounted :
  qualified_hold_request op source mounted = Some (mounted, op) -> source = Some mounted.
Proof.
  destruct source as [requested|]; cbn; [|discriminate].
  destruct (Nat.eqb requested mounted) eqn:equal; [|discriminate].
  apply Nat.eqb_eq in equal. now subst requested.
Qed.

Print Assumptions qualified_hold_requires_exact_mount.
