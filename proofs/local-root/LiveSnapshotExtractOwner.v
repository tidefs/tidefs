(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.PeanoNat.
Import ListNotations.

(* The resolver supplies the distinct reachable UUIDs for the requested
   name. Only a singleton authorizes these snapshot requests: create,
   list, extract, send, and bookmark edits. *)
Definition snapshot_owner {Uuid : Type} (reachable : list Uuid) : option Uuid :=
  match reachable with
  | [owner] => Some owner
  | _ => None
  end.

Theorem request_targets_the_unique_uuid {Uuid : Type} (reachable : list Uuid) owner :
  snapshot_owner reachable = Some owner -> reachable = [owner].
Proof. destruct reachable as [|first [|second rest]]; cbn; congruence. Qed.

Theorem two_reachable_uuids_refuse_before_request {Uuid : Type} (first second : Uuid) rest :
  snapshot_owner (first :: second :: rest) = None.
Proof. reflexivity. Qed.

Print Assumptions request_targets_the_unique_uuid.
Print Assumptions two_reachable_uuids_refuse_before_request.

(* A refusal with reachable candidates needs disambiguation, not recovery of
   an unavailable owner. Only a singleton can advance to an owner request. *)
Inductive named_owner_refusal := NoReachableOwner | AmbiguousLiveOwner.

Definition named_owner_refusal_for {Uuid : Type} (reachable : list Uuid) :=
  match reachable with
  | [] => Some NoReachableOwner
  | [_] => None
  | _ => Some AmbiguousLiveOwner
  end.

Theorem multiple_reachable_owners_require_disambiguation {Uuid : Type}
    (first second : Uuid) rest :
  named_owner_refusal_for (first :: second :: rest) = Some AmbiguousLiveOwner /\
  snapshot_owner (first :: second :: rest) = None.
Proof. split; reflexivity. Qed.

Print Assumptions multiple_reachable_owners_require_disambiguation.

(* The selected filesystem handle is usable for a qualified extraction only
   if the catalog still maps the source to that exact mounted dataset. *)
Definition admits_named_extract (source : option nat) (mounted : nat) : bool :=
  match source with Some requested => Nat.eqb requested mounted | None => false end.

Theorem named_extract_requires_exact_mount source mounted :
  admits_named_extract source mounted = true <-> source = Some mounted.
Proof.
  destruct source as [requested|]; cbn.
  - rewrite Nat.eqb_eq. split; intro H; congruence.
  - split; discriminate.
Qed.

Print Assumptions named_extract_requires_exact_mount.

(* The owner acknowledges only a complete spool after leaving the Pool.
   A failed stage or an incomplete reply never reaches stdout. *)
Definition spool_ack (staged released published : bool) :=
  andb staged (andb released published).

Definition copy_spool (staged released published reply : bool) :=
  andb (spool_ack staged released published) reply.

Theorem stdout_requires_complete_spool_and_released_owner staged released published reply :
  copy_spool staged released published reply = true ->
  staged = true /\ released = true /\ published = true /\ reply = true.
Proof. destruct staged, released, published, reply; cbn; intuition discriminate. Qed.

(* A destination that can call back into the owner receives data only from
   the completed host stage, and publication still requires a vacant name. *)
Definition copy_to_fuse (staged released : bool) := andb staged released.
Definition publish_fuse_output (staged released copied vacant : bool) :=
  andb (copy_to_fuse staged released) (andb copied vacant).

Theorem fuse_output_refuses_while_source_is_borrowed staged copied vacant :
  publish_fuse_output staged false copied vacant = false.
Proof. destruct staged; reflexivity. Qed.

Theorem fuse_output_requires_completed_copy_and_vacant_name staged released copied vacant :
  publish_fuse_output staged released copied vacant = true ->
  staged = true /\ released = true /\ copied = true /\ vacant = true.
Proof. destruct staged, released, copied, vacant; cbn; intuition discriminate. Qed.
