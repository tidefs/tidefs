(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Price roots at the current, not original, catalog size. While attached,
   the seal and writer point to the same claim. A replacement must pay for
   itself before detaching, even when the new size is exactly unchanged. *)
Definition cost fixed roots price := fixed + roots * price.
Inductive Disposition := Attached | Replaced | Transferred.
Definition held state fixed price := match state with
  | Attached => 0 | Replaced => fixed + price | Transferred => fixed end.
Definition after state fixed next price := match state with
  | Attached => fixed + price | Replaced => next | Transferred => price end.
Theorem seal_never_borrows_a_sibling state fixed next price peers :
  fixed + price + peers <= held state fixed price + after state fixed next price + peers.
Proof. destruct state; cbn; lia. Qed.
Theorem detached_exact_headroom fixed roots price request free :
  cost fixed roots price <= free ->
  request <= free - cost fixed roots price ->
  cost fixed roots price + request <= free.
Proof. lia. Qed.
Theorem replacement_debit_survives_reprice fixed peers n next price :
  cost (peers + fixed + next) (n+2) price - held Replaced fixed price =
  cost (peers + next) (n+1) price.
Proof. unfold cost, held. nia. Qed.
Theorem staged_root_retained fixed peers n price :
  cost (peers + fixed) (n+1) price - held Transferred fixed price =
  cost peers (n+1) price.
Proof. unfold cost, held. lia. Qed.
Print Assumptions seal_never_borrows_a_sibling.
Print Assumptions replacement_debit_survives_reprice.

(* The volume keeps its original claim through all member barriers. The
   installed pairs are not additional append credit. Reprice the unpaid
   suffix and the other roots at the same live catalog price. *)
Theorem volume_payment_keeps_peers fixed other roots price installed suffix staged files :
  installed + suffix <= fixed ->
  installed + (suffix + price) + (cost other roots price + staged + files) <=
  cost (other + fixed) (S roots) price + staged + files.
Proof. unfold cost. rewrite Nat.mul_succ_l. lia. Qed.

Theorem volume_rejoin_exact_floor fixed other roots price staged files :
  cost (other + fixed) (S roots) price + staged + files - (fixed + price) =
  cost other roots price + staged + files.
Proof. unfold cost. rewrite Nat.mul_succ_l. lia. Qed.

(* Install, its selector and a canceled WRITE do not acknowledge a flush.
   Only a verified join with the exclusive cut and the ordinary final
   barrier can consume the attached claim. *)
Definition volume_paid joined current exclusive selected :=
  joined && current && exclusive && selected.

Theorem volume_refusal_retains_debit joined current exclusive selected fixed price :
  joined = false \/ current = false \/ exclusive = false \/ selected = false ->
  (if volume_paid joined current exclusive selected then 0 else fixed + price) = fixed + price.
Proof. destruct joined, current, exclusive, selected; cbn; intuition discriminate. Qed.

Print Assumptions volume_payment_keeps_peers.
Print Assumptions volume_rejoin_exact_floor.
Print Assumptions volume_refusal_retains_debit.

(* A verified body is no longer a host install turn. Keep the original
   volume debit and its receipt while another selector holds the cut. *)
Inductive volume_turn := Installing | Paid (receipt : nat) | Finished | Canceled.

Definition advance_paid turn (cut current confirmed : bool) :=
  match turn with
  | Paid receipt =>
      if cut then
        if current && confirmed then Finished else Canceled
      else Paid receipt
  | other => other
  end.

Definition cancel_volume turn (drained : bool) : volume_turn * bool :=
  match turn with
  | Installing => (Canceled, negb drained)
  | _ => (Canceled, false)
  end.

Theorem busy_keeps_the_exact_paid_receipt receipt current confirmed :
  advance_paid (Paid receipt) false current confirmed = Paid receipt.
Proof. reflexivity. Qed.

Theorem paid_success_requires_cut_and_current_confirmed_root receipt cut current confirmed :
  advance_paid (Paid receipt) cut current confirmed = Finished ->
  cut = true /\ current = true /\ confirmed = true.
Proof. destruct cut, current, confirmed; simpl; intuition discriminate. Qed.

Theorem canceling_paid_work_does_not_fence_the_member receipt drained :
  cancel_volume (Paid receipt) drained = (Canceled, false).
Proof. reflexivity. Qed.

Theorem canceling_unknown_custody_still_fences :
  cancel_volume Installing false = (Canceled, true).
Proof. reflexivity. Qed.

Print Assumptions busy_keeps_the_exact_paid_receipt.
Print Assumptions paid_success_requires_cut_and_current_confirmed_root.
Print Assumptions canceling_paid_work_does_not_fence_the_member.
Print Assumptions canceling_unknown_custody_still_fences.

(* One canonical cut accepts either the whole prepared graph or the suffix
   of a verified prefix. No ordinary caller may spend the captured floor
   while the two barriers are outstanding. *)
Inductive volume_selection :=
| ReadyVolume (installed : nat)
| SelectingVolume (installed : nat) (dependencies_verified : bool)
| SelectedVolume | LostVolume.

Definition issue_volume stage turn current admitted :=
  match stage with
  | ReadyVolume paid =>
      if turn && current && admitted then SelectingVolume paid false else stage
  | _ => stage
  end.

Definition finish_volume stage (exact barrier : bool) :=
  match stage with
  | SelectingVolume paid verified =>
      if exact then
        if barrier then
          if verified then SelectedVolume else SelectingVolume paid true
        else stage
      else LostVolume
  | _ => stage
  end.

Definition abandon_volume stage :=
  match stage with SelectingVolume _ _ => LostVolume | _ => stage end.

Theorem volume_selector_not_reposted paid verified turn current admitted :
  issue_volume (SelectingVolume paid verified) turn current admitted = SelectingVolume paid verified.
Proof. reflexivity. Qed.

Theorem volume_barrier_before_ack paid turn current admitted exact barrier :
  finish_volume (issue_volume (ReadyVolume paid) turn current admitted) exact barrier <> SelectedVolume.
Proof. destruct turn, current, admitted, exact, barrier; cbn; discriminate. Qed.

Theorem volume_ack_only_after_verified_dependencies paid verified exact barrier :
  finish_volume (SelectingVolume paid verified) exact barrier = SelectedVolume ->
  verified = true /\ exact = true /\ barrier = true.
Proof. destruct verified, exact, barrier; cbn; intuition discriminate. Qed.

Theorem volume_timeout_after_post_is_not_retryable paid verified :
  abandon_volume (SelectingVolume paid verified) = LostVolume.
Proof. reflexivity. Qed.
Print Assumptions volume_selector_not_reposted.
Print Assumptions volume_barrier_before_ack.
Print Assumptions volume_ack_only_after_verified_dependencies.
Print Assumptions volume_timeout_after_post_is_not_retryable.

(* The export can request the complete mirror turn only if this mounted
   owner already owns predecessor retirement for the named inventory.
   Do not substitute absence of the singleton selector as evidence. *)
Module MountedVolumeRoster.
From Stdlib Require Import Arith Bool.
Inductive proof := Singleton (slot : nat) | Mirror (digest epoch : nat).
Definition current (p : proof) (indexed : option nat) inventory local both d e :=
  match p, indexed with
  | Singleton a, Some b => a =? b
  | Mirror x y, None => inventory && local && both && (x =? d) && (y =? e)
  | _, _ => false
  end.
Theorem no_inferred_retirement x y i a l b d e :
  current (Mirror x y) i a l b d e = true ->
  i = None /\ a = true /\ l = true /\ b = true /\ x = d /\ y = e.
Proof. destruct i; simpl; [discriminate|]. rewrite !andb_true_iff, !Nat.eqb_eq. tauto. Qed.
Print Assumptions no_inferred_retirement.
End MountedVolumeRoster.

(* During a volume checkpoint the old root price is also the new
   price. No new file claim can enter the ledger. A file can only
   start an independent install using its existing fixed component. *)
Module ProtectedFileDuringVolume.
Definition covered (prepaid fixed rootprice peers workspace used : nat) :=
  (used <=? fixed) && (fixed + rootprice + peers + workspace <=? prepaid).
Theorem unchanged_floor prepaid fixed price peers prep installed :
  covered prepaid fixed price peers prep installed = true ->
  installed + (fixed - installed) + price + peers + prep <= prepaid.
Proof. unfold covered. rewrite andb_true_iff, !Nat.leb_le. lia. Qed.
Theorem refuse_extra prepaid fixed price peers prep :
  covered prepaid fixed price peers prep (S fixed) = false.
Proof. unfold covered. destruct (S fixed <=? fixed) eqn:E; [apply Nat.leb_le in E; lia|reflexivity]. Qed.
Inductive Result := Select | Wait | Guard.
Definition suffix (posted held : bool) := if posted then Select else if held then Wait else Guard.
Theorem no_fallback_over_file posted : suffix posted true <> Guard.
Proof. destruct posted; discriminate. Qed.
Print Assumptions unchanged_floor.
Print Assumptions refuse_extra.
Print Assumptions no_fallback_over_file.
End ProtectedFileDuringVolume.

(* The provider already installed a prefix outside the replay window.
   Revalidate all receipts before charging only the unspent part of that
   debit against current free space. Do not refund the ledger early. *)
Module VerifiedSuffix.
Definition fits (verified : bool) (paid due own peers free : nat) :=
  verified && (paid + due <=? own) && (own - paid + peers <=? free).
Theorem suffix_funded v paid due own peers free :
  fits v paid due own peers free = true ->
  v = true /\ due + peers <= free /\ paid + due <= own.
Proof. unfold fits. rewrite !andb_true_iff, !Nat.leb_le. intuition lia. Qed.
Theorem exact_tail paid due peers : fits true paid due (paid + due) peers (due + peers) = true.
Proof. unfold fits. rewrite !andb_true_iff, !Nat.leb_le. intuition lia. Qed.
Print Assumptions suffix_funded.
Print Assumptions exact_tail.
End VerifiedSuffix.
