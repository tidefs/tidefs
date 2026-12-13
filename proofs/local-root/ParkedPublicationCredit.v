(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One Pool append frontier before posting a seal. Sealed bytes include
   the unfinished append, its selection and recovery workspace. All
   amounts are in the same units on one member. Nothing here authorizes
   changing the replay frontier, acknowledging data or reusing a range. *)
Definition admits free peers sealed successor :=
  peers + sealed + successor <=? free.

Theorem no_credit_from_outstanding_io free peers sealed successor :
  admits free peers sealed successor = true ->
  successor <= free - (peers + sealed).
Proof. unfold admits. rewrite Nat.leb_le. lia. Qed.

Theorem settlement_preserves_successor_and_peer_claims free peers sealed successor spent :
  admits free peers sealed successor = true -> spent <= sealed ->
  peers + successor <= free - spent.
Proof. unfold admits. rewrite Nat.leb_le. lia. Qed.

Theorem one_short_refuses_even_when_both_separately_fit peers sealed successor :
  0 < sealed -> 0 < successor ->
  let free := peers + sealed + successor - 1 in
  admits free peers sealed 0 = true /\ admits free peers 0 successor = true /\
  admits free peers sealed successor = false.
Proof.
  intros Hsealed Hsuccessor. cbv zeta. unfold admits.
  repeat split.
  - apply Nat.leb_le. lia.
  - apply Nat.leb_le. lia.
  - apply Nat.leb_gt. lia.
Qed.

Inductive seal_state := InFlight | Installed | Fenced.
Definition spendable_from_seal state limit spent :=
  match state with Installed => limit - spent | InFlight | Fenced => 0 end.

Theorem unknown_or_failed_seal_releases_nothing state limit spent :
  state <> Installed -> spendable_from_seal state limit spent = 0.
Proof. destruct state; intuition. Qed.

Print Assumptions no_credit_from_outstanding_io.
Print Assumptions settlement_preserves_successor_and_peer_claims.
Print Assumptions one_short_refuses_even_when_both_separately_fit.
Print Assumptions unknown_or_failed_seal_releases_nothing.
