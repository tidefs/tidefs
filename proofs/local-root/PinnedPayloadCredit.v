(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.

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

(* Funding version, independent of byte delta and of when a worker starts.
   The logical owner exposes a successfully admitted version with its edit;
   a discarded preparation can leave a gap, never a dependency. *)
Module FundedCut.
Record version := { owner : nat; stamp : nat }.
Definition covers (cut v : version) : bool :=
  Nat.eqb (owner cut) (owner v) && (0 <? stamp v) && (stamp v <=? stamp cut).
Definition fresh (cut : version) := {| owner := owner cut; stamp := S (stamp cut) |}.
Theorem no_late_body cut v : covers cut v = true ->
  owner v = owner cut /\ 0 < stamp v /\ stamp v <= stamp cut.
Proof.
  unfold covers. rewrite !andb_true_iff, Nat.eqb_eq, Nat.ltb_lt, Nat.leb_le.
  intuition congruence.
Qed.
Theorem same_charge_replacement cut : covers cut (fresh cut) = false.
Proof.
  unfold covers. apply andb_false_iff. right. apply Nat.leb_gt. cbn. lia.
Qed.
Theorem no_foreign_seal cut v : owner cut <> owner v -> covers cut v = false.
Proof. unfold covers. intros H. apply Nat.eqb_neq in H. now rewrite H. Qed.
Print Assumptions no_late_body.
Print Assumptions same_charge_replacement.
End FundedCut.

(* The temporary physical turn can end before a drain completes. Its
   logical keys, including materialized keys, remain covered independently. *)
From Stdlib Require Import List.
Module FileDrain.
Record lease := { dataset : nat; members : list nat }.
Definition touches (l : lease) d i := dataset l = d /\ In i (members l).
Definition permits (ls : list lease) d i := forall l, In l ls -> ~ touches l d i.
Theorem held_before_handoff l ls i : In i (members l) ->
  ~ permits (l :: ls) (dataset l) i.
Proof. intros M P. apply (P l (or_introl eq_refl)). now split. Qed.
Theorem disjoint_same_number l ls d i : dataset l <> d -> permits ls d i ->
  permits (l :: ls) d i.
Proof. intros N P x [<-|H]. unfold touches. tauto. apply P. exact H. Qed.
Print Assumptions held_before_handoff.
Print Assumptions disjoint_same_number.
End FileDrain.

Module ClosedDrain.
Record scope := { ds : nat; through : nat; keys : list nat }.
Definition covers (s : scope) (d k revision : nat) : Prop :=
  d = ds s /\ List.In k (keys s) /\ revision <= through s.
Definition admit (s : scope) (d : nat) : Prop := d <> ds s.
Theorem no_late_charge s d k v : through s < v -> ~ covers s d k v.
Proof. unfold covers; intros H [_ [_ L]]. lia. Qed.
Theorem no_crossover s d k v : admit s d -> ~ covers s d k v.
Proof. unfold admit, covers. intros H [E _]. now apply H. Qed.
Theorem release_unrelated s d : ds s <> d -> admit s d.
Proof. unfold admit; congruence. Qed.
Print Assumptions no_late_charge.
Print Assumptions no_crossover.
Print Assumptions release_unrelated.
End ClosedDrain.


(* The admission cut fixes the list of bodies, not the contents of all
   future calls to write. A younger file must have its own funded row. *)
Module MaterializingCut.
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.
Record version := { inode : nat; base : nat; edit : nat; debit : nat }.
Record group := { frozen : list version; open_rows : list version; through : nat }.
Definition joinable (g : group) (v : version) : Prop :=
  In v (frozen g) /\ debit v <= through g.
Definition extend (g : group) (v : version) : group :=
  {| frozen := frozen g; open_rows := v :: open_rows g; through := through g |}.
Definition successor (g : group) (v : version) : Prop :=
  through g < debit v /\ base v < edit v /\
  ~ In (inode v) (map inode (frozen g ++ open_rows g)).
Definition exact (v : version) (joined : bool) (live : option version) : Prop :=
  if joined then live = None else live = Some v.
Theorem old_interval g v w : joinable (extend g v) w <-> joinable g w.
Proof. reflexivity. Qed.
Theorem new_not_joinable g v : successor g v -> ~ joinable (extend g v) v.
Proof. unfold successor, joinable. simpl. intros [H _] [_ K]. lia. Qed.
Theorem newer_keeps_obligation v : ~ exact v false None.
Proof. simpl. discriminate. Qed.
Theorem changed_credit_not_covered v w : debit v <> debit w -> ~ exact v false (Some w).
Proof. simpl. intros H E. injection E as E. subst w. contradiction. Qed.
Theorem fresh_cannot_replace g v w : successor g v -> In w (frozen g) -> inode v <> inode w.
Proof.
  intros [_ [_ H]] I E. apply H. rewrite E. apply in_map. apply in_or_app. now left.
Qed.
Print Assumptions old_interval.
Print Assumptions new_not_joinable.
Print Assumptions newer_keeps_obligation.
Print Assumptions changed_credit_not_covered.
Print Assumptions fresh_cannot_replace.
End MaterializingCut.


Module ImageAdmission.
From Stdlib Require Import Bool Arith.
Inductive milestone := Preparing | Placed | Collected | Selecting.
Inductive terminal := Untouched | Changed | Failed.
Definition emitting (phase : milestone) :=
  match phase with Placed => true | _ => false end.
Definition reserve (stage : milestone) (ticket current available : nat) :=
  emitting stage && (ticket =? current) && (0 <? available).
Definition repark (before : bool) (t : terminal) :=
  match t with Untouched => before | _ => false end.
Theorem offered_in_window s t c a : reserve s t c a = true -> s = Placed /\ t = c /\ 0 < a.
Proof.
  unfold reserve. rewrite !andb_true_iff, Nat.eqb_eq, Nat.ltb_lt.
  destruct s; simpl; intuition congruence.
Qed.
Theorem no_duplicate before t : repark before t = true -> before = true /\ t = Untouched.
Proof. destruct t, before; simpl; intuition congruence. Qed.
Print Assumptions offered_in_window.
Print Assumptions no_duplicate.
End ImageAdmission.


Module FiniteClosure.
From Stdlib Require Import Arith Bool Lia.
(* Each materializing cut has one finite bound shared by all of its
   installations, including any late guarded closure. A refusal to split
   does not reopen admission or reduce the existing bill. *)
Definition payable (earlier later jobs cap bytes floor raw logical : nat) :=
  jobs < cap /\ earlier + later + bytes + floor <= Nat.min raw logical.
Definition select (reversible : bool) (old young : nat) :=
  if reversible then (old, young) else (old + young, 0).
Theorem survives_unsplit old young n cap bytes floor raw logical :
  payable old young n cap bytes floor raw logical ->
  S n <= cap /\ fst (select false old (young + bytes)) + floor <= raw /\
  fst (select false old (young + bytes)) + floor <= logical.
Proof. unfold payable. simpl. lia. Qed.
Theorem no_debt_erased old young reversible :
  fst (select reversible old young) + snd (select reversible old young) = old + young.
Proof. destruct reversible; simpl; lia. Qed.
Print Assumptions survives_unsplit.
Print Assumptions no_debt_erased.
End FiniteClosure.


Module BodyCustody.
From Stdlib Require Import Arith Bool.
Inductive source := Independent | Contiguous | Checkpoint | Absent.
Definition admission (body : source) (busy : bool) (paid held : nat) (lineage current : nat) :=
  match body with
  | Independent => negb busy && (lineage =? current)
  | Contiguous => busy && (lineage =? current) && (held <=? paid)
  | _ => false
  end.
Theorem prefix_remains_paid busy p h l c : admission Contiguous busy p h l c = true ->
  busy = true /\ l = c /\ h <= p.
Proof. simpl. rewrite !andb_true_iff, Nat.eqb_eq, Nat.leb_le. tauto. Qed.
Theorem checkpoint_cannot_lend busy p h l c : admission Checkpoint busy p h l c = false.
Proof. reflexivity. Qed.
Theorem other_selector_blocks p h l c : admission Independent true p h l c = false.
Proof. reflexivity. Qed.
Print Assumptions prefix_remains_paid.
Print Assumptions checkpoint_cannot_lend.
Print Assumptions other_selector_blocks.
End BodyCustody.
