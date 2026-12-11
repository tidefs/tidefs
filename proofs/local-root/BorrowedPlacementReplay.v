From Coq Require Import Bool List.
Import ListNotations.

(* The parsed immutable record is the same at each check. Media reads,
   seal implementation and locator/target matching are outside this model. *)
Definition make_decision {Device : Type} (seal width : bool)
    (targets : list Device) : option (list Device) :=
  if seal && width then Some targets else None.

Theorem borrowed_validation_preserves_target_order :
  forall (Device : Type) seal width (targets : list Device)
    (matches : list Device -> bool),
    (match make_decision seal width targets with
     | Some copied => matches copied
     | None => false
     end) = (seal && width && matches targets).
Proof. intros. destruct seal, width; reflexivity. Qed.

(* The outer decoder has already checked this same replay authority.
   Distinct media observations must each satisfy their own decoder. *)
Theorem decode_reuses_its_own_validation :
  forall seal width targets_match wire_complete strict_fields,
    ((seal && width) && wire_complete && (seal && width && targets_match) &&
      (seal && width && targets_match) && strict_fields) =
    (wire_complete && (seal && width && targets_match) && strict_fields).
Proof. intros. destruct seal, width, targets_match, wire_complete, strict_fields;
  reflexivity. Qed.

Print Assumptions borrowed_validation_preserves_target_order.
Print Assumptions decode_reuses_its_own_validation.
