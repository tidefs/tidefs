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

(* Observe the shutdown flag inside the registry turn, not at dispatch.
   An empty checked path is a valid result only for the admitted turn. *)
Definition local_export_receipt {Path} (already_shutting_down : bool)
    (checked_path : option Path) (completed : bool) :=
  if already_shutting_down then None
  else receipt None (Some checked_path) completed.

Theorem losing_local_export_cannot_borrow_completion Path
    (checked_path : option Path) completed :
  local_export_receipt true checked_path completed = None.
Proof. reflexivity. Qed.

Theorem admitted_headless_export_keeps_its_empty_receipt Path :
  @local_export_receipt Path false None true = Some None.
Proof. reflexivity. Qed.

Print Assumptions losing_local_export_cannot_borrow_completion.
Print Assumptions admitted_headless_export_keeps_its_empty_receipt.
