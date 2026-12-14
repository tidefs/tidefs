(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat.

(* The adapter plans against the selected catalog and retains the same Pool
   claim. The writer compares the exact snapshot reference and, for nested
   targets, the destination parent identity before publishing. *)
Definition activate_clone_writer claim source_valid destination_valid :=
  claim && source_valid && destination_valid.

Definition may_publish_clone claim source_valid destination_valid same_snapshot same_parent :=
  activate_clone_writer claim source_valid destination_valid && same_snapshot && same_parent.

Theorem invalid_clone_operand_cannot_activate claim source destination :
  source = false \/ destination = false ->
  activate_clone_writer claim source destination = false.
Proof. destruct claim, source, destination; cbn; intuition discriminate. Qed.

Theorem clone_publication_needs_the_admitted_snapshot_and_parent claim source destination same_snapshot same_parent :
  may_publish_clone claim source destination same_snapshot same_parent = true ->
  claim = true /\ source = true /\ destination = true /\ same_snapshot = true /\ same_parent = true.
Proof. destruct claim, source, destination, same_snapshot, same_parent; cbn; intuition discriminate. Qed.

Print Assumptions invalid_clone_operand_cannot_activate.
Print Assumptions clone_publication_needs_the_admitted_snapshot_and_parent.

(* A nonempty captured map must authenticate both before writable recovery
   and again before publication. None denotes a valid sparse map. *)
Definition verified_clone_map (node : option bool) :=
  match node with None => true | Some verified => verified end.

Definition activate_clone_with_map claim source destination node :=
  activate_clone_writer claim source destination && verified_clone_map node.

Definition publish_clone_with_map claim source destination snapshot parent inspected recovered :=
  may_publish_clone claim source destination snapshot parent &&
    verified_clone_map inspected && verified_clone_map recovered.

Theorem unreadable_clone_map_does_not_activate claim source destination :
  activate_clone_with_map claim source destination (Some false) = false.
Proof. unfold activate_clone_with_map. cbn. apply andb_false_r. Qed.

Theorem unreadable_recovered_clone_map_does_not_publish claim source destination snapshot parent inspected :
  publish_clone_with_map claim source destination snapshot parent inspected (Some false) = false.
Proof. unfold publish_clone_with_map. cbn. apply andb_false_r. Qed.

(* Promotion and deletion must also rejoin the checked identity and lineage. *)
Definition may_publish_clone_change claim valid_target same_clone same_lineage :=
  claim && valid_target && same_clone && same_lineage.

Theorem clone_change_needs_the_admitted_target claim valid same_clone same_lineage :
  may_publish_clone_change claim valid same_clone same_lineage = true ->
  claim = true /\ valid = true /\ same_clone = true /\ same_lineage = true.
Proof. destruct claim, valid, same_clone, same_lineage; cbn; intuition discriminate. Qed.

Print Assumptions clone_change_needs_the_admitted_target.

(* Promotion removes lineage but keeps the clone's own map. The exported
   path must verify its entry point before activation; both carriers verify
   the currently selected clone map before removing lineage. *)
Definition activate_promotion claim valid retained :=
  claim && valid && verified_clone_map retained.

Definition publish_promotion claim valid same_clone same_lineage retained :=
  may_publish_clone_change claim valid same_clone same_lineage && verified_clone_map retained.

Theorem unreadable_promoted_map_cannot_activate claim valid :
  activate_promotion claim valid (Some false) = false.
Proof. unfold activate_promotion. cbn. apply andb_false_r. Qed.

Theorem unreadable_recovered_promoted_map_cannot_sever_lineage claim valid same_clone same_lineage :
  publish_promotion claim valid same_clone same_lineage (Some false) = false.
Proof. unfold publish_promotion. cbn. apply andb_false_r. Qed.

(* Proposed placement check in addition to the current identity gate.
   None is a failed resolution, not an omitted request. Some p names an
   authenticated decision scoped to its policy source and revision.
   A top-level clone uses the reserved root ID even before its filesystem
   exists. A nested clone still needs a real destination parent. *)
Module DestinationPlacement.
Definition approve (admitted current : option nat) :=
  match admitted, current with
  | Some a, Some c => Nat.eqb a c
  | _, _ => false
  end.

Theorem publication_exact claim source destination snapshot parent admitted current :
  (may_publish_clone claim source destination snapshot parent && approve admitted current) = true <->
  may_publish_clone claim source destination snapshot parent = true /\
  exists p, admitted = Some p /\ current = Some p.
Proof.
  rewrite andb_true_iff. apply and_iff_compat_l.
  destruct admitted as [a|], current as [c|]; cbn [approve].
  - rewrite Nat.eqb_eq. split.
    + intro E. subst. now exists c.
    + intros [p [A C]]. congruence.
  - split; [discriminate|intros [p [_ C]]; discriminate].
  - split; [discriminate|intros [p [A _]]; discriminate].
  - split; [discriminate|intros [p [A _]]; discriminate].
Qed.

Example same_parent_is_not_enough :
  may_publish_clone true true true true true = true /\
  approve (Some 1) None = false /\ approve None None = false /\
  approve (Some 1) (Some 2) = false.
Proof. repeat split; reflexivity. Qed.

Print Assumptions publication_exact.
End DestinationPlacement.
