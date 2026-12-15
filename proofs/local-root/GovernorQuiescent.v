(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.

(* The published bit summarizes the last committed set of category
   signals. A transfer publishes after both fields have been refreshed.
   Readers of a raised bit obtain a new locked sample; no bytes are admitted
   on the basis of either observation. *)
Definition governor_has_pressure (categories : list bool) := existsb (fun x => x) categories.

Theorem no_pressure_snapshot_has_no_raised_category categories :
  governor_has_pressure categories = false ->
  forall category, In category categories -> category = false.
Proof.
  unfold governor_has_pressure. intros Quiet category Member.
  destruct category; [|reflexivity].
  assert (Raised : existsb (fun x => x) categories = true).
  { apply existsb_exists. now exists true. }
  congruence.
Qed.

Theorem transfer_keeps_pressure_when_destination_is_raised others :
  governor_has_pressure (false :: true :: others) = true.
Proof. reflexivity. Qed.

Print Assumptions no_pressure_snapshot_has_no_raised_category.
Print Assumptions transfer_keeps_pressure_when_destination_is_raised.
