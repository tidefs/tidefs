(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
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
