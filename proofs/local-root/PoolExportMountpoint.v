(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The export preflight supplies the path of a checked primary, if any.
   Refusal and failed completion produce no receipt. Outside the local FUSE
   registry the existing carrier locator is unchanged. *)
Definition receipt {Path} (startup : option Path)
    (local_preflight : option (option Path)) (completed : bool) :=
  if completed then Some (match local_preflight with
                          | Some observed => observed
                          | None => startup
                          end)
  else None.

Theorem local_receipt_reports_only_the_checked_path Path (startup observed : option Path) :
  receipt startup (Some observed) true = Some observed.
Proof. reflexivity. Qed.

Theorem failed_export_has_no_receipt Path (startup : option Path) preflight :
  receipt startup preflight false = None.
Proof. reflexivity. Qed.

Theorem other_carrier_keeps_its_locator Path (startup : option Path) :
  receipt startup None true = Some startup.
Proof. reflexivity. Qed.

Print Assumptions local_receipt_reports_only_the_checked_path.
Print Assumptions failed_export_has_no_receipt.
Print Assumptions other_carrier_keeps_its_locator.
