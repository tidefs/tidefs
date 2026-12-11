(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool List.
Import ListNotations.

(* These identifiers stand for exact typed bindings, not generation-only
   comparisons. Selection and evidence capture are outside this model. *)
Record capture := Capture {
  incarnation : nat;
  ticket : nat;
  pool_root : nat;
  dataset : nat;
  predecessor : nat;
  candidate : nat;
  authority : nat
}.

Record edge := Edge { role : nat; key : nat; signed_binding : nat }.

Record identity := Identity {
  member : nat;
  topology : nat;
  payload_slot : nat;
  receipt_slot : nat
}.

Record checked := Checked { dependency : edge; placement : identity }.

Definition capture_eq (a b : capture) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Definition edge_eq (a b : edge) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Definition identity_eq (a b : identity) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Definition same_capture a b := if capture_eq a b then true else false.
Definition same_edge a b := if edge_eq a b then true else false.
Definition same_identity a b := if identity_eq a b then true else false.

(* [required] is the signed validator's complete traversal, not the
   worker's claimed subset. [current] is an owner-checked slot lookup. *)
Fixpoint recheck (required : list edge) (result : list checked)
    (current : edge -> option identity) : bool :=
  match required, result with
  | [], [] => true
  | e :: required', seen :: result' =>
      match current e with
      | Some live => same_edge (dependency seen) e &&
          same_identity (placement seen) live && recheck required' result' current
      | None => false
      end
  | _, _ => false
  end.

Definition admit captured live required result current
    (within_grant quiescent install_ready slots_held typed_root_read : bool) :=
  same_capture captured live && within_grant && quiescent && install_ready &&
  recheck required result current && slots_held && typed_root_read.

Theorem recheck_requires_exact_coverage required result current :
  recheck required result current = true ->
  map dependency result = required /\
  Forall (fun seen => current (dependency seen) = Some (placement seen)) result.
Proof.
  revert result. induction required as [| e required IH]; intros [| seen result] H;
    cbn [recheck] in H; try discriminate.
  - split; reflexivity || constructor.
  - destruct (current e) as [live|] eqn:E; [|discriminate].
    apply andb_true_iff in H as [Head Tail].
    apply andb_true_iff in Head as [EdgeMatch IdentityMatch].
    unfold same_edge in EdgeMatch. destruct (edge_eq (dependency seen) e); [|discriminate].
    unfold same_identity in IdentityMatch.
    destruct (identity_eq (placement seen) live); [|discriminate].
    destruct (IH result Tail) as [Coverage Matches].
    split; [simpl; congruence|]. constructor; [congruence|exact Matches].
Qed.

Theorem admit_requires_current_capture_and_typed_root_read captured live required result current
    within_grant quiescent install_ready slots_held typed_root_read :
  admit captured live required result current within_grant quiescent install_ready slots_held typed_root_read = true ->
  captured = live /\ typed_root_read = true /\ slots_held = true.
Proof.
  unfold admit. repeat rewrite andb_true_iff. intros [[[[[[CaptureMatch _] _] _] _] Held] Read].
  unfold same_capture in CaptureMatch. destruct (capture_eq captured live); [intuition|discriminate].
Qed.

Example same_root_with_relocated_payload_is_refused :
  let c := Capture 1 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  admit c c [e] [Checked e (Identity 1 1 12 13)] (fun _ => Some (Identity 1 1 14 13))
    true true true true true = false.
Proof. reflexivity. Qed.

Example complete_evidence_cannot_replace_the_final_media_read :
  let c := Capture 1 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  let slot := Identity 1 1 12 13 in
  admit c c [e] [Checked e slot] (fun _ => Some slot)
    true true true true false = false.
Proof. reflexivity. Qed.

Example a_replaced_receipt_slot_is_refused_even_with_the_same_payload_slot :
  let c := Capture 1 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  admit c c [e] [Checked e (Identity 1 1 12 13)] (fun _ => Some (Identity 1 1 12 14))
    true true true true true = false.
Proof. reflexivity. Qed.

Example authenticated_root_does_not_cover_an_omitted_edge :
  let c := Capture 1 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  admit c c [e] [] (fun _ => Some (Identity 1 1 12 13))
    true true true true true = false.
Proof. reflexivity. Qed.

Example a_fresh_import_does_not_accept_the_old_completion :
  let c := Capture 1 4 8 2 16 17 1 in
  let live := Capture 2 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  let slot := Identity 1 1 12 13 in
  admit c live [e] [Checked e slot] (fun _ => Some slot)
    true true true true true = false.
Proof. reflexivity. Qed.

(* Cold recovery checks the bytes after selection. A stable identity does
   not tell the handoff whether an inherited body will pass that check. *)
Definition cold_admit selected inherited_body_valid := selected && inherited_body_valid.

Example stable_inherited_slot_can_select_but_fail_cold_open :
  let c := Capture 1 4 8 2 16 17 1 in
  let e := Edge 1 7 9 in
  let slot := Identity 1 1 12 13 in
  let selected := admit c c [e] [Checked e slot] (fun _ => Some slot)
    true true true true true in
  selected = true /\ cold_admit selected false = false.
Proof. split; reflexivity. Qed.

Print Assumptions stable_inherited_slot_can_select_but_fail_cold_open.
Print Assumptions recheck_requires_exact_coverage.
Print Assumptions admit_requires_current_capture_and_typed_root_read.

(* The candidate projection can use only the captured metadata. Raw
   recovery is a separate choice, not a fallback for a missing object. *)
Inductive metadata_source :=
| Candidate (checked_objects : nat -> option nat)
| RawRecovery (raw_objects : nat -> option nat).

Definition metadata_at source key :=
  match source with Candidate objects | RawRecovery objects => objects key end.

Theorem candidate_missing_metadata_stays_missing checked_objects key :
  checked_objects key = None -> metadata_at (Candidate checked_objects) key = None.
Proof. exact (fun missing => missing). Qed.

Print Assumptions candidate_missing_metadata_stays_missing.
