(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

(* Receipt/payload pairs stand for exact checked physical identities, not
   just the object key or even the same logical receipt bytes. *)
Record Scope := scope {
  owner : nat;
  dataset : nat;
  selected_dataset_root : nat;
  policy_and_layout : nat;
  source_pair : nat;
  destination_pair : nat;
}.

Record Capture := capture {
  payload_scope : Scope;
  selected_pool_root : nat;
}.

Definition payload_reusable prepared current := payload_scope prepared = payload_scope current.

Definition select_attempt (original current : Capture) (signed_transaction final_read : Prop) :=
  original = current /\ signed_transaction /\ final_read.

Theorem sibling_publication_does_not_consume_payload s old_pool next_pool :
  payload_reusable (capture s old_pool) (capture s next_pool).
Proof. reflexivity. Qed.

Theorem reusable_payload_cannot_rebind_selection s old_pool next_pool signed final_read :
  old_pool <> next_pool -> ~select_attempt (capture s old_pool) (capture s next_pool) signed final_read.
Proof. intros Changed [E _]. apply Changed. exact (f_equal selected_pool_root E). Qed.

Theorem changed_destination_refuses_reuse prepared current :
  destination_pair (payload_scope prepared) <> destination_pair (payload_scope current) ->
  ~payload_reusable prepared current.
Proof. intros Changed E. apply Changed. exact (f_equal destination_pair E). Qed.

Theorem changed_source_root_refuses_reuse prepared current :
  selected_dataset_root (payload_scope prepared) <> selected_dataset_root (payload_scope current) ->
  ~payload_reusable prepared current.
Proof. intros Changed E. apply Changed. exact (f_equal selected_dataset_root E). Qed.

Theorem fresh_capture_is_not_a_signed_transaction current final_read :
  ~select_attempt current current False final_read.
Proof. intros [_ [Impossible _]]. exact Impossible. Qed.

Print Assumptions sibling_publication_does_not_consume_payload.
Print Assumptions reusable_payload_cannot_rebind_selection.
Print Assumptions changed_destination_refuses_reuse.
Print Assumptions changed_source_root_refuses_reuse.
Print Assumptions fresh_capture_is_not_a_signed_transaction.
