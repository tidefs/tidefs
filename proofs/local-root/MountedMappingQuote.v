(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* Prices in Pool logical append units from the pinned singleton trial.
   The shared chunk and checkpoint terms cancel. This model checks only
   the quote; it does not authorize or certify a physical append. *)
Definition flat_bill rows := 769 + 40 * rows.
Definition flat_hold rows := flat_bill rows + 40.
Definition fixed_path_bill := 2 * 4173 + 949.

Theorem fixed_path_exceeds_flat_hold rows :
  flat_hold rows < fixed_path_bill <-> rows <= 212.
Proof. unfold flat_hold, flat_bill, fixed_path_bill; lia. Qed.

Theorem fixed_path_fits_flat_hold rows :
  fixed_path_bill <= flat_hold rows <-> 213 <= rows.
Proof. unfold flat_hold, flat_bill, fixed_path_bill; lia. Qed.

(* A reservation made using the selected shape must cover it, whether or
   not that shape happens to cost less than the retired encoding. *)
Theorem selected_shape_must_fit claim (stable : bool) rows :
  (if stable then fixed_path_bill else flat_bill rows) <= claim ->
  stable = true -> claim = flat_hold rows -> 213 <= rows.
Proof. intros fits -> ->. now apply fixed_path_fits_flat_hold. Qed.

(* The experiment imposes an upper ceiling after the ordinary Pool check.
   The existing claims and protected floor are one combined debit here. *)
Definition funded (limit protected charge : nat) :=
  charge <= limit - protected.

Theorem one_short_refuses protected charge :
  0 < charge -> ~ funded (protected + charge - 1) protected charge.
Proof. unfold funded; lia. Qed.

Theorem exact_limit_accepts protected charge :
  funded (protected + charge) protected charge.
Proof. unfold funded; lia. Qed.

Theorem peer_release_recovers_credit other peer charge :
  0 < peer -> 0 < charge ->
  ~ funded (other + peer + charge - 1) (other + peer) charge /\
  funded (other + peer + charge - 1) other charge.
Proof. unfold funded; lia. Qed.
