(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter holds the exact admission record while probing. A failed
   probe passes a still-pending owner to the existing export/unwind path. *)
Inductive Labels := Unchanged | Pending | Active.
Inductive Access := Refused | ReadOnly | Writable.

Definition claim requested_readonly :=
  if requested_readonly : bool then Unchanged else Pending.

Definition after_probe labels access exact_claim :=
  match labels, access, exact_claim with
  | Pending, Writable, true => Active
  | _, _, _ => labels
  end.

Definition writes_on_export labels :=
  match labels with Active => true | _ => false end.

Theorem failed_probe_and_unwind_cannot_touch_labels ro exact_claim :
  writes_on_export (after_probe (claim ro) Refused exact_claim) = false.
Proof. now destruct ro. Qed.

Theorem resolved_readonly_cannot_touch_labels ro exact_claim :
  writes_on_export (after_probe (claim ro) ReadOnly exact_claim) = false.
Proof. now destruct ro. Qed.

Theorem replaced_claim_cannot_activate ro :
  after_probe (claim ro) Writable false = claim ro.
Proof. now destruct ro. Qed.

Theorem admitted_writable_exports_active_labels :
  writes_on_export (after_probe (claim false) Writable true) = true.
Proof. reflexivity. Qed.

Print Assumptions failed_probe_and_unwind_cannot_touch_labels.
Print Assumptions resolved_readonly_cannot_touch_labels.
Print Assumptions replaced_claim_cannot_activate.
Print Assumptions admitted_writable_exports_active_labels.

(* The standalone Pool's claim starts Pending, even if a predecessor's
   carrier is being recovered. A fresh refusal releases only the claim.
   A takeover refusal keeps custody of the existing carrier; neither
   path activates or exports labels for a refused startup. *)
Inductive CarrierClaim := Fresh | Takeover.

Definition refused_carrier_unwind kind :=
  match kind with
  | Fresh => (writes_on_export (after_probe Pending Refused true), false)
  | Takeover => (false, true)
  end.

Theorem standalone_refusal_does_not_write_or_drop_takeover kind :
  refused_carrier_unwind kind =
    (false, match kind with Fresh => false | Takeover => true end).
Proof. now destruct kind. Qed.

Print Assumptions standalone_refusal_does_not_write_or_drop_takeover.
