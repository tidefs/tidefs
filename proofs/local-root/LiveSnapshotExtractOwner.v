(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The resolver supplies the distinct reachable UUIDs for the requested
   name. Only a singleton can authorize sending the extraction request. *)
Definition extract_owner {Uuid : Type} (reachable : list Uuid) : option Uuid :=
  match reachable with
  | [owner] => Some owner
  | _ => None
  end.

Theorem request_targets_the_unique_uuid {Uuid : Type} (reachable : list Uuid) owner :
  extract_owner reachable = Some owner -> reachable = [owner].
Proof. destruct reachable as [|first [|second rest]]; cbn; congruence. Qed.

Theorem two_reachable_uuids_refuse_before_request {Uuid : Type} (first second : Uuid) rest :
  extract_owner (first :: second :: rest) = None.
Proof. reflexivity. Qed.

Print Assumptions request_targets_the_unique_uuid.
Print Assumptions two_reachable_uuids_refuse_before_request.
