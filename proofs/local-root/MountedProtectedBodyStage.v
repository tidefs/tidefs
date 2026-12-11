From Stdlib Require Import Arith Lia.

(* Capacity is above the established recovery reserve and stop header.
   Placement already prices whole body frames or their ordered references,
   all receipts, the dependent parent and any receipt-generation marker. *)
Definition funded available stage closure following other :=
  stage + closure + following + other <= available.

Theorem smaller_body_stage_cannot_spend_publication
    available stage actual closure following other :
  funded available stage closure following other ->
  actual <= stage -> closure + following + other <= available - actual.
Proof. unfold funded; lia. Qed.

Theorem insufficient_complete_stage_cannot_use_protected_tail
    available stage closure following other :
  available < stage + closure + following + other ->
  ~ funded available stage closure following other.
Proof. unfold funded; lia. Qed.

(* No operation has started on a preflight refusal. A staged but unselected
   body changes physical debt, not the root visible to recovery. *)
Inductive phase := Unstarted | Staged | Selected.
Definition visible_root (before after : nat) (at_phase : phase) :=
  match at_phase with Selected => after | _ => before end.

Theorem unselected_body_leaves_old_root before after p :
  p <> Selected -> visible_root before after p = before.
Proof. destruct p; cbn; congruence. Qed.

Print Assumptions smaller_body_stage_cannot_spend_publication.
Print Assumptions insufficient_complete_stage_cannot_use_protected_tail.
Print Assumptions unselected_body_leaves_old_root.
