(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive name_class := Body | OrdinaryReceipt | Canonical | Internal.
Definition detached_name k :=
  match k with Body | OrdinaryReceipt => true | _ => false end.
Definition store_row := detached_name.
Definition native_row := detached_name.

Theorem same_detached_key_policy k : store_row k = native_row k.
Proof. reflexivity. Qed.
Theorem detached_cannot_add_authority :
  store_row Canonical = false /\ native_row Internal = false.
Proof. split; reflexivity. Qed.

Record split_evidence := {
  linked_base_pair : bool;
  first_selector_slot : bool;
  settled_receipt_pair_in_base : bool;
  no_intent_or_prepared_suffix : bool;
  foreign_epoch : bool;
}.
Definition inspect_empty_split write e :=
  negb write && linked_base_pair e && first_selector_slot e &&
  settled_receipt_pair_in_base e && no_intent_or_prepared_suffix e && foreign_epoch e.

Theorem split_exception_never_authorizes_a_writer e : inspect_empty_split true e = false.
Proof. reflexivity. Qed.
Theorem split_exception_never_skips_current_epoch e :
  foreign_epoch e = false -> inspect_empty_split false e = false.
Proof. intro H. unfold inspect_empty_split. rewrite H. apply andb_false_r. Qed.
Theorem unlinked_split_has_no_exception first receipt quiet foreign :
  inspect_empty_split false
    {|linked_base_pair := false; first_selector_slot := first;
      settled_receipt_pair_in_base := receipt; no_intent_or_prepared_suffix := quiet;
      foreign_epoch := foreign|} = false.
Proof. reflexivity. Qed.
Print Assumptions same_detached_key_policy.
Print Assumptions detached_cannot_add_authority.
Print Assumptions split_exception_never_authorizes_a_writer.
Print Assumptions split_exception_never_skips_current_epoch.
Print Assumptions unlinked_split_has_no_exception.
