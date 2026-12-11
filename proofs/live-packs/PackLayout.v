(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia PeanoNat Strings.String.
Import ListNotations.
(* Header and canonical frames occupy one block each. A pack's authenticated
   count, not the new-write target, governs every range read. *)
Definition body_slot count slot := slot <? count.
Definition offset slot := (S slot)*4096.
Theorem inside_object count slot : body_slot count slot=true ->
  4096 <= offset slot /\ offset slot+4096 <= offset count.
Proof. unfold body_slot,offset; rewrite Nat.ltb_lt;lia. Qed.
Theorem distinct_slots_disjoint a b : a<b -> offset a+4096<=offset b.
Proof. unfold offset;lia. Qed.
Theorem beyond_body_refused count slot : count<=slot -> body_slot count slot=false.
Proof. apply Nat.ltb_ge. Qed.
Inductive check := Owner | Root | Volume.
(* In the opted-in quota path the locked directory is checked before
   creation, the opened stage before payload writes, and the directory
   again before linking. Identity is not proof of an enforced limit. *)
Definition quota_payload directory stage := directory && stage.
Definition quota_link directory stage before_link := quota_payload directory stage && before_link.

Theorem quota_payload_requires_both_observations directory stage :
  quota_payload directory stage = true -> directory = true /\ stage = true.
Proof. apply andb_true_iff. Qed.

Theorem quota_link_requires_current_directory directory stage before_link :
  quota_link directory stage before_link = true -> before_link = true.
Proof. unfold quota_link. rewrite andb_true_iff. tauto. Qed.

Print Assumptions quota_payload_requires_both_observations.
Print Assumptions quota_link_requires_current_directory.
Definition required := [Owner;Root;Volume].
Definition current (holds:check->bool) := forallb holds required.
Theorem install_exact holds : current holds=true <-> forall c,holds c=true.
Proof. unfold current;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
(* A side copy supplies payload only under the current trusted identity and a
   successful verifier. A stale or broken destination cannot grant local reuse. *)
Definition choose current_frame (entry:option (nat*nat)) (verify:nat->nat->bool) :=
  match entry with Some (expected,bytes) => if (expected =? current_frame) && verify expected bytes then Some bytes else None | None=>None end.
Theorem copy_read_sound f e ok b : choose f e ok=Some b -> ok f b=true.
Proof. destruct e as [[r x]|];simpl;try discriminate;destruct ((r =? f) && ok r x) eqn:E;try discriminate;intro H;inversion H;subst. apply andb_true_iff in E as [R B];apply Nat.eqb_eq in R;now subst. Qed.

(* Reuse one checked descriptor only within a request. The pin denotes
   the exact pack receipt and its owning directory, not just a pathname.
   A selected row still has its own slot bound and frame verifier. *)
Definition read_checked pin pack (opened : nat * nat * nat) slot body expected verify :=
  let '(opened_pin, opened_pack, count) := opened in
  if (pin =? opened_pin) && (pack =? opened_pack) && body_slot count slot
  then choose expected body verify else None.
Theorem checked_pack_read_exact pin pack p id count slot body expected verify bytes :
  read_checked pin pack (p,id,count) slot body expected verify = Some bytes ->
  pin=p /\ pack=id /\ slot<count /\ verify expected bytes=true.
Proof.
  unfold read_checked. destruct ((pin =? p) && (pack =? id) && body_slot count slot) eqn:H;
    [|discriminate]. unfold body_slot in H.
  rewrite !andb_true_iff, !Nat.eqb_eq, Nat.ltb_lt in H.
  intro R. apply copy_read_sound in R. tauto.
Qed.

(* One rejected header can be remembered in a request. A failed transfer or
   body check cannot condemn a different frame, and the next request is fresh. *)
Inductive pack_failure := HeaderRejected | ReadFailed | FrameRejected.
Definition remember_rejection (key : nat * nat) failure :=
  match failure with HeaderRejected => Some key | _ => None end.
Definition skip_header (rejected : option (nat * nat)) pin pack :=
  match rejected with
  | Some (p, id) => (pin =? p) && (pack =? id)
  | None => false
  end.

Theorem skip_only_same_rejected_header key failure pin pack :
  skip_header (remember_rejection key failure) pin pack = true <->
  key = (pin, pack) /\ failure = HeaderRejected.
Proof.
  destruct key as [p id], failure; simpl; try (split; intuition discriminate).
  rewrite andb_true_iff, !Nat.eqb_eq. split.
  - intros [-> ->]. auto.
  - intros [H _]. now inversion H.
Qed.

Theorem fresh_request_rechecks_header pin pack : skip_header None pin pack = false.
Proof. reflexivity. Qed.

(* An absent name rules out opening any frame from the same receipt for
   this request. A failed transfer still says nothing about another frame. *)
Inductive pack_open_result := NameMissing | OtherOpenFailure | Opened.
Definition remember_missing (key : nat * nat) result :=
  match result with NameMissing => Some key | _ => None end.

Theorem skip_only_same_missing_pack key result pin pack :
  skip_header (remember_missing key result) pin pack = true <->
  key = (pin, pack) /\ result = NameMissing.
Proof.
  destruct key as [p id], result; simpl; try (split; intuition discriminate).
  rewrite andb_true_iff, !Nat.eqb_eq. split.
  - intros [-> ->]. auto.
  - intros [H _]. now inversion H.
Qed.

Theorem fresh_request_reopens_pack pin pack : skip_header None pin pack = false.
Proof. reflexivity. Qed.

(* The create descriptor holds the inode live. Reopening its name is only
   admissible if the descriptor names that same device and inode. *)
Definition reopen_exact (held observed : nat * nat) :=
  (fst held =? fst observed) && (snd held =? snd observed).
Theorem reopened_pack_has_exact_inode held observed :
  reopen_exact held observed = true -> held = observed.
Proof.
  destruct held, observed; unfold reopen_exact; simpl.
  rewrite andb_true_iff, !Nat.eqb_eq. intros [-> ->]. reflexivity.
Qed.
(* Collecting contiguous sectors does not authenticate either one. *)
Definition first_frame (header_ok frame_ok : nat -> bool) (pair : nat * nat) :=
  if header_ok (fst pair) && frame_ok (snd pair) then Some (snd pair) else None.

Theorem combined_first_frame_requires_both_checks header_ok frame_ok h f bytes :
  first_frame header_ok frame_ok (h, f) = Some bytes ->
  bytes = f /\ header_ok h = true /\ frame_ok f = true.
Proof.
  unfold first_frame; simpl. destruct (header_ok h && frame_ok f) eqn:E;
    [|discriminate]. apply andb_true_iff in E. intros [= <-]. tauto.
Qed.
(* A request-local span only supplies sectors. Failure discards the span,
   and every selected sector still uses its own checked reference. *)
Definition span_body start slot (span : option (list (nat * nat))) single :=
  match span with
  | Some sectors => if start <=? slot then
      match nth_error sectors (slot - start) with Some bytes => Some bytes | None => single end
    else single
  | None => single
  end.

Theorem span_failure_uses_exact_read start slot single :
  span_body start slot None single = single.
Proof. reflexivity. Qed.

Theorem span_read_checks_its_own_frame start slot span single pin pack p id count expected verify bytes :
  read_checked pin pack (p,id,count) slot (span_body start slot span single) expected verify = Some bytes ->
  pin=p /\ pack=id /\ slot<count /\ verify expected bytes=true.
Proof. apply checked_pack_read_exact. Qed.

Theorem span_within_pack count start width slot :
  start + width <= count -> start <= slot < start + width -> body_slot count slot = true.
Proof. unfold body_slot. rewrite Nat.ltb_lt. lia. Qed.
(* A follow refresh may keep an existing object only as a complete pack.
   Rows are the verified equalities to the newly selected ordered references. *)
Definition reuse_complete same_inode header_ok first count (rows : list bool) :=
  same_inode && header_ok && (first =? 0) && (count =? List.length rows) && forallb id rows.

Theorem reuse_complete_exact same_inode header_ok first count rows :
  reuse_complete same_inode header_ok first count rows = true ->
  same_inode = true /\ header_ok = true /\ first = 0 /\
  count = List.length rows /\ Forall (fun row => row = true) rows.
Proof.
  unfold reuse_complete. rewrite !andb_true_iff, !Nat.eqb_eq, forallb_forall.
  rewrite Forall_forall. simpl. tauto.
Qed.
(* Candidate width comes from the held object, not the desired batch.
   A shorter candidate still requires complete readback. *)
Definition reuse_fits count target budget remaining :=
  (0 <? count) && (count <=? target) && (count <=? budget) && (count <=? remaining).

Theorem short_reuse_checks_complete_prefix same_inode header_ok first count rows target budget remaining :
  reuse_fits count target budget remaining = true ->
  reuse_complete same_inode header_ok first count rows = true ->
  0 < List.length rows <= target /\ List.length rows <= budget /\
  List.length rows <= remaining /\ same_inode = true /\ header_ok = true /\
  first = 0 /\ Forall (fun row => row = true) rows.
Proof.
  unfold reuse_fits. rewrite !andb_true_iff, Nat.ltb_lt, !Nat.leb_le.
  intros [[[Positive Target] Budget] Remaining] Reuse.
  apply reuse_complete_exact in Reuse as (Inode & Header & Start & Count & Rows).
  now subst count.
Qed.
Print Assumptions short_reuse_checks_complete_prefix.

(* Lookahead only bounds staging. A placement found later is not a
   receipt; it must still pass whole-pack verification on its own tick. *)
Fixpoint rows_before_reuse (later : list bool) : nat :=
  match later with
  | [] => 1
  | true :: _ => 1
  | false :: tail => S (rows_before_reuse tail)
  end.

Theorem fresh_batch_stops_before_reusable_row before after :
  Forall (eq false) before ->
  rows_before_reuse (List.app before (true :: after)) = S (List.length before).
Proof. induction 1 as [|x tail E All IH]; simpl; [reflexivity|now subst x; rewrite IH]. Qed.
Print Assumptions fresh_batch_stops_before_reusable_row.

(* A contended optional local directory supplies no pack capability. It does
   not decide whether the independently checked member may attach. *)
Inductive directory_result := DirectoryOpen | DirectoryBusy | DirectoryInvalid.
Inductive auxiliary_start := StartWorker | MemberOnly | RefuseAttach.

Definition auxiliary_admission follow mirror result :=
  match result with
  | DirectoryOpen => StartWorker
  | DirectoryBusy => if follow && negb mirror then MemberOnly else RefuseAttach
  | DirectoryInvalid => RefuseAttach
  end.

Theorem member_only_when_busy_local_follow follow mirror result :
  auxiliary_admission follow mirror result = MemberOnly <->
  follow = true /\ mirror = false /\ result = DirectoryBusy.
Proof. destruct follow, mirror, result; simpl; intuition discriminate. Qed.

(* A refused anonymous create adds no row or pin. Follow preserves any
   verified prefix of this cut; the usual full-view gate still applies. *)
Inductive tier_failure := ReadOnlyCreate | LaterTierFailure.
Definition retry_read_only follow failure :=
  match failure with
  | ReadOnlyCreate => follow
  | LaterTierFailure => false
  end.

Theorem readonly_retry_requires_follow_before_creation follow failure :
  retry_read_only follow failure = true <-> follow = true /\ failure = ReadOnlyCreate.
Proof. destruct follow, failure; simpl; intuition discriminate. Qed.

Inductive deferred_action := Abandon | Hold | Restage.
Definition deferred_copy (same_cut due : bool) :=
  if same_cut then if due then Restage else Hold else Abandon.

Theorem deferred_copy_never_resumes_stale due :
  deferred_copy false due = Abandon.
Proof. reflexivity. Qed.

Theorem deferred_restage_requires_exact_cut_and_deadline same_cut due :
  deferred_copy same_cut due = Restage <-> same_cut = true /\ due = true.
Proof. destruct same_cut, due; simpl; intuition discriminate. Qed.
Print Assumptions readonly_retry_requires_follow_before_creation.
Print Assumptions deferred_copy_never_resumes_stale.
Print Assumptions deferred_restage_requires_exact_cut_and_deadline.

(* The create-time pin enters the retire queue when a linked seal fails.
   A retry must pass the existing exact retirement gate first. An integrity
   mismatch is not a storage EIO and does not qualify. *)
Inductive linked_result := VerifiedSeal | StorageEio | IntegrityMismatch.
Inductive seal_action := AcceptSeal | WaitForRetirement | StopSeal.
Definition linked_seal_action (follow : bool) result :=
  match result with
  | VerifiedSeal => AcceptSeal
  | StorageEio => if follow then WaitForRetirement else StopSeal
  | IntegrityMismatch => StopSeal
  end.

Theorem only_linked_eio_defers_seal follow result :
  linked_seal_action follow result = WaitForRetirement <->
  follow = true /\ result = StorageEio.
Proof. destruct follow, result; simpl; intuition discriminate. Qed.

Theorem failed_readback_does_not_supply_a_receipt follow :
  linked_seal_action follow StorageEio <> AcceptSeal.
Proof. destruct follow; discriminate. Qed.

Print Assumptions only_linked_eio_defers_seal.
Print Assumptions failed_readback_does_not_supply_a_receipt.

Local Open Scope string_scope.
Definition rustcheck c := match c with Owner=>"same"|Root=>"exact"|Volume=>"self.id == v.id" end.
Definition cut_guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "pack_cut_guard" Eval vm_compute in cut_guard.

(* Quota observations are taken before opening the anonymous stage and before
   linking. The kernel owns allocation enforcement between observations. *)
Definition seal_under_quota (strict before_open before_link : bool) :=
  negb strict || (before_open && before_link).

Theorem strict_seal_requires_both_observations before_open before_link :
  seal_under_quota true before_open before_link = true <->
    before_open = true /\ before_link = true.
Proof. unfold seal_under_quota; simpl; apply andb_true_iff. Qed.

Theorem legacy_seal_needs_no_quota_observation before_open before_link :
  seal_under_quota false before_open before_link = true.
Proof. reflexivity. Qed.

Print Assumptions strict_seal_requires_both_observations.
Print Assumptions legacy_seal_needs_no_quota_observation.

(* Treat a changed, absent or unreadable admitted marker as a failed
   observation. This models only an observed cut, not an admin fence. *)
Definition seal_under_owner (marked at_create at_link : bool) :=
  negb marked || (at_create && at_link).

Theorem admitted_marker_change_prevents_link at_create at_link :
  seal_under_owner true at_create at_link = true <->
    at_create = true /\ at_link = true.
Proof. simpl; apply andb_true_iff. Qed.

Theorem unmarked_owner_check_is_compatible at_create at_link :
  seal_under_owner false at_create at_link = true.
Proof. reflexivity. Qed.

Print Assumptions admitted_marker_change_prevents_link.
Print Assumptions unmarked_owner_check_is_compatible.

(* Complete reuse still requires every row in each batch. A failed transfer
   contributes only the results of fresh individual-sector verification. *)
Definition reused_chunk (complete : bool) (batch sectors : list bool) :=
  forallb id (if complete then batch else sectors).

Theorem complete_reuse_chunk_checks_each_row batch sectors :
  reused_chunk true batch sectors = true -> Forall (fun row => row = true) batch.
Proof. unfold reused_chunk; simpl. rewrite forallb_forall, Forall_forall. auto. Qed.

Theorem failed_reuse_chunk_cannot_supply_a_row batch sectors :
  reused_chunk false batch sectors = true -> Forall (fun row => row = true) sectors.
Proof. unfold reused_chunk; simpl. rewrite forallb_forall, Forall_forall. auto. Qed.

Print Assumptions complete_reuse_chunk_checks_each_row.
Print Assumptions failed_reuse_chunk_cannot_supply_a_row.
