(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia PeanoNat Strings.String.
Import ListNotations.
(* Each acquired handle names one pack incarnation. Only the last release can
   enqueue it; a queued candidate cannot resurrect or vend another handle. *)
Inductive life := Live (extra:nat) | Queued | Unlinked | Synced.
Inductive step : life -> life -> Prop :=
| pin n : step (Live n) (Live (S n))
| release n : step (Live (S n)) (Live n)
| last : step (Live 0) Queued
| unlink : step Queued Unlinked
| sync : step Unlinked Synced
| retry_sync : step Unlinked Unlinked.
Definition handles s := match s with Live n=>S n|_=>0 end.
Theorem no_unlink_while_pinned s : step s Unlinked -> handles s=0.
Proof. intro H;inversion H;reflexivity. Qed.
Theorem after_unlink_no_reunlink s : step Unlinked s -> s=Synced \/ s=Unlinked.
Proof. intro H;inversion H;auto. Qed.

(* Moving a lease does not release it. Admission accounts for the complete
   new pack. Closing an exact lease returns its charge; this does not model
   external descriptors or space charged by the backing filesystem. *)
Definition custody_admit used bytes limit :=
  if Nat.leb (used + bytes) limit then Some (used + bytes) else None.

Theorem custody_admitted_total used bytes limit next :
  custody_admit used bytes limit = Some next ->
  next = used + bytes /\ next <= limit.
Proof.
  unfold custody_admit. destruct (Nat.leb (used + bytes) limit) eqn:fits;
    intro admitted; inversion admitted.
  split; [reflexivity | now apply Nat.leb_le in fits].
Qed.

Theorem custody_release_exact other bytes : other + bytes - bytes = other.
Proof. lia. Qed.

Local Open Scope string_scope.
Redirect "pack_custody_admit" Eval vm_compute in
  "used.checked_add(bytes).filter(|next| *next <= limit)".
Local Close Scope string_scope.
Print Assumptions custody_admitted_total.
Print Assumptions custody_release_exact.

Definition node_custody_fits start pages limit :=
  Nat.leb pages (limit - start).

Theorem node_custody_bounded start pages limit :
  0 < pages -> node_custody_fits start pages limit = true -> start + pages <= limit.
Proof. unfold node_custody_fits. intros positive fits. apply Nat.leb_le in fits. lia. Qed.

(* The kernel grants only disjoint ranges. This inductive accounting assumes
   the range starts are ordered; holes are allowed and consume no credit. *)
Inductive node_ranges : nat -> nat -> list (nat * nat) -> Prop :=
| empty_ranges first limit : first <= limit -> node_ranges first limit []
| more_ranges first limit start pages rest :
    first <= start -> node_ranges (start + pages) limit rest ->
    node_ranges first limit ((start, pages) :: rest).

Theorem node_ranges_fit first limit rows :
  node_ranges first limit rows ->
  first + fold_right (fun row total => snd row + total) 0 rows <= limit.
Proof. intros ranges. induction ranges; simpl; lia. Qed.

Local Open Scope string_scope.
Redirect "pack_node_custody_fits" Eval vm_compute in
  "pages <= limit.saturating_sub(start)".
Local Close Scope string_scope.
Print Assumptions node_custody_bounded.
Print Assumptions node_ranges_fit.

(* A shared anchor blocks policy changes even before there is a policy.
   A surviving lease retains the anchor independently of its attachment. *)
Definition node_policy_change (anchor_exclusive file_exclusive : bool)
    (current : option nat) (initialize : bool) (pages : nat) :=
  if anchor_exclusive then
    match current with
    | None => if initialize then Some pages else None
    | Some _ => if andb file_exclusive (negb initialize) then Some pages else None
    end
  else None.

Theorem shared_anchor_blocks_change file current initialize pages :
  node_policy_change false file current initialize pages = None.
Proof. reflexivity. Qed.

Theorem live_file_blocks_resize anchor old pages :
  node_policy_change anchor false (Some old) false pages = None.
Proof. now destruct anchor. Qed.

Theorem idle_policy_resizes old pages :
  node_policy_change true true (Some old) false pages = Some pages.
Proof. reflexivity. Qed.

Print Assumptions shared_anchor_blocks_change.
Print Assumptions live_file_blocks_resize.
Print Assumptions idle_policy_resizes.

(* An interrupted read supplies no header evidence. The follow worker retries
   inspection of the same queued inode, not the unlink. The subsequent
   complete header observation must still pass the ordinary identity gate. *)
Inductive header_result := ExactHeader | WrongHeader | HeaderEio.
Inductive inspection_action := UnlinkOwned | RetryInspection | RefuseInspection.
(* A mirror changes neither the local inode custody nor unlink eligibility. *)
Definition inspect_retirement (follow _mirrored exact_inode : bool) header :=
  if exact_inode then
    match header with
    | ExactHeader => UnlinkOwned
    | WrongHeader => RefuseInspection
    | HeaderEio => if follow then RetryInspection else RefuseInspection
    end
  else RefuseInspection.

Theorem interrupted_header_keeps_candidate_queued mirrored exact_inode :
  inspect_retirement true mirrored exact_inode HeaderEio = RetryInspection <-> exact_inode = true.
Proof. now destruct exact_inode. Qed.

Theorem retry_still_requires_exact_header follow mirrored exact_inode header :
  inspect_retirement follow mirrored exact_inode header = UnlinkOwned ->
  exact_inode = true /\ header = ExactHeader.
Proof. destruct follow, exact_inode, header; simpl; intuition discriminate. Qed.
Print Assumptions interrupted_header_keeps_candidate_queued.
Print Assumptions retry_still_requires_exact_header.

(* The same queued inode stays at the head after unlink, and the worker
   neither stages data nor credits it while the directory sync is pending.
   Retrying requires reaching the monotonic deadline; it cannot re-unlink. *)
Inductive retirement_action := Wait | SyncDirectory | Release | NoRetirement.
Definition resume_retirement (pending due synced : bool) : retirement_action :=
  if pending then
    if synced then Release else if due then SyncDirectory else Wait
  else NoRetirement.

Theorem unconfirmed_retirement_cannot_release due :
  resume_retirement true due false <> Release.
Proof. now destruct due. Qed.

Theorem retirement_retry_keeps_unlinked_inode due :
  resume_retirement true due false = if due then SyncDirectory else Wait.
Proof. reflexivity. Qed.

Theorem only_confirmed_retirement_releases pending due synced :
  resume_retirement pending due synced = Release -> pending = true /\ synced = true.
Proof. now destruct pending, due, synced. Qed.

Print Assumptions unconfirmed_retirement_cannot_release.
Print Assumptions retirement_retry_keeps_unlinked_inode.
Print Assumptions only_confirmed_retirement_releases.

(* The carrier has already drained and the copy/mirror worker joined. Only
   the installed reference belonging to this directory session is released;
   an independent pin still prevents enqueue. Close does not list the store. *)
Definition detach follow clean own s :=
  if follow && clean && own then
    match s with Live 0 => Queued | Live (S n) => Live n | other => other end
  else s.
Theorem detach_does_not_queue_an_independently_pinned_pack follow clean own n :
  handles (detach follow clean own (Live (S n))) > 0.
Proof. unfold detach. destruct (follow && clean && own); simpl; lia. Qed.
Theorem only_owned_follow_pack_on_clean_detach_can_be_queued follow clean own n :
  detach follow clean own (Live n) = Queued ->
  follow = true /\ clean = true /\ own = true /\ n = 0.
Proof. destruct follow, clean, own, n; simpl; intuition discriminate. Qed.

(* Pending work does not grant permission to continue after losing custody.
   A directory refusal is auxiliary: it does not change the drained root. *)
Inductive observation := RetireIdle | RetireConfirmed | RetireMissing | RetireRefused.
Definition continue_retirement result :=
  match result with RetireIdle | RetireConfirmed => true | RetireMissing | RetireRefused => false end.
Fixpoint retirement_prefix observations : list observation :=
  match observations with
  | [] => []
  | result :: rest => result ::
      (if continue_retirement result then retirement_prefix rest else [])
  end.
Theorem detach_stops_at_unconfirmed result rest :
  result = RetireMissing \/ result = RetireRefused -> retirement_prefix (result :: rest) = [result].
Proof. intros [-> | ->]; reflexivity. Qed.
Print Assumptions detach_stops_at_unconfirmed.

(* Worker exit and detach share the follow worker's retirement state. *)
Definition advance_retirement (stopped : bool) result :=
  stopped || negb (continue_retirement result).
Definition may_retire (stopped : bool) := negb stopped.
Theorem retirement_refusal_survives_detach result :
  result = RetireMissing \/ result = RetireRefused ->
  may_retire (advance_retirement false result) = false.
Proof. intros [-> | ->]; reflexivity. Qed.
Theorem stopped_retirement_cannot_resume result :
  advance_retirement true result = true.
Proof. reflexivity. Qed.
Print Assumptions retirement_refusal_survives_detach.
Print Assumptions stopped_retirement_cannot_resume.

(* A failed pop restores the exact head ahead of any new candidates.
   Detach inspects only the head before it may advance. *)
Definition retirement_queue (head : nat) (tail : list nat) (confirmed : bool) :=
  if confirmed then tail else head :: tail.

Theorem failed_retirement_is_first_on_detach head tail newly_queued :
  hd_error (retirement_queue head (tail ++ newly_queued) false) = Some head.
Proof. reflexivity. Qed.
Print Assumptions failed_retirement_is_first_on_detach.

(* Successful create/link establishes cleanup custody before directory sync
   and readback. A failed prepare cannot issue a read receipt. *)
Definition prepare_end (owned synced checked : bool) : option life :=
  if owned then Some (if synced && checked then Live 0 else Queued) else None.

Theorem failed_prepare_custody owned synced checked :
  synced && checked = false ->
  (prepare_end owned synced checked = Some Queued <-> owned = true).
Proof. intro H. unfold prepare_end. rewrite H. destruct owned; intuition discriminate. Qed.

Theorem prepare_receipt_requires_sync_and_check owned synced checked n :
  prepare_end owned synced checked = Some (Live n) ->
  owned = true /\ synced = true /\ checked = true.
Proof. destruct owned, synced, checked; simpl; intuition discriminate. Qed.

(* A Linux follow pass, including one with a mirror, can retry a directory EIO after its own
   successful link. Sync failed before readback, so the existing pin
   supplies only retirement custody. Stage is reached later from an idle
   queue; a missing or conflicting entry cannot authorize another stage. *)
Definition failed_link_sync_retry linux follow (_mirrored : bool) owned directory_eio :=
  linux && follow && owned && directory_eio.

Theorem failed_link_sync_only_queues_owned_unreadable_pack
    linux follow mirrored owned directory_eio :
  failed_link_sync_retry linux follow mirrored owned directory_eio = true ->
  linux = true /\ follow = true /\ directory_eio = true /\
  prepare_end owned false false = Some Queued.
Proof. destruct linux, follow, owned, directory_eio; simpl; intuition discriminate. Qed.
Print Assumptions failed_link_sync_only_queues_owned_unreadable_pack.

(* Only the Linux anonymous phase can classify a capacity refusal.
   Publication or uncertain custody is not a cache miss. A capacity
   refusal suppresses its exact root only until the monotonic deadline. *)
Inductive pack_failure := ProjectQuota | NoSpace | OtherIo.
Definition capacity_bypass follow anonymous error :=
  follow && anonymous && (match error with ProjectQuota | NoSpace => true | OtherIo => false end).
Definition capacity_waits prior root now not_before :=
  (prior =? root) && (now <? not_before).

Theorem capacity_bypass_requires_anonymous_follow follow anonymous error :
  capacity_bypass follow anonymous error = true ->
  follow = true /\ anonymous = true /\ (error = ProjectQuota \/ error = NoSpace).
Proof. destruct follow, anonymous, error; simpl; intuition discriminate. Qed.

(* An error at the link boundary is recoverable only when the original
   descriptor confirms zero links. A failed stat is not that evidence. *)
Definition failed_link_bypass follow (links : option nat) error :=
  capacity_bypass follow (match links with Some 0 => true | _ => false end) error.

Theorem failed_link_bypass_requires_unlinked_inode follow links error :
  failed_link_bypass follow links error = true ->
  follow = true /\ links = Some 0 /\ (error = ProjectQuota \/ error = NoSpace).
Proof.
  destruct links as [[|n]|]; simpl.
  - intros H. apply capacity_bypass_requires_anonymous_follow in H as (F & _ & E).
    auto.
  - now destruct follow.
  - now destruct follow.
Qed.
Print Assumptions failed_link_bypass_requires_unlinked_inode.

(* CopyService checks this under the owner after processing retirement;
   expiration permits fresh staging, not installation or allocation credit. *)
Theorem capacity_wait_only_for_same_root_before_deadline prior root now not_before :
  capacity_waits prior root now not_before = true <->
    prior = root /\ now < not_before.
Proof. unfold capacity_waits. now rewrite andb_true_iff, Nat.eqb_eq, Nat.ltb_lt. Qed.

Theorem capacity_retries_at_deadline root deadline :
  capacity_waits root root deadline deadline = false.
Proof. unfold capacity_waits. now rewrite Nat.ltb_irrefl, andb_false_r. Qed.
Print Assumptions capacity_retries_at_deadline.

(* Refusal suppresses the failed plan, not an advancing head. Compare the
   installed copy to the head under the owner lock. Its last pin still
   controls retirement; withdrawal does not grant allocation credit. *)
Definition quota_withdraw owns (current installed : nat) :=
  owns && negb (installed =? current).

Theorem quota_withdraw_requires_owned_stale_copy owns current installed :
  quota_withdraw owns current installed = true ->
  owns = true /\ installed <> current.
Proof.
  unfold quota_withdraw. now rewrite andb_true_iff, negb_true_iff, Nat.eqb_neq.
Qed.

(* Selective withdrawal starts from a changed live row in this exact
   failed batch. It removes references to one held pack, not disk credit. *)
Definition selective_withdraw current failed owned changed :=
  (current =? failed) && owned && changed.

Theorem selective_withdraw_needs_exact_failed_batch current failed owned changed :
  selective_withdraw current failed owned changed = true ->
  current = failed /\ owned = true /\ changed = true.
Proof. unfold selective_withdraw. rewrite !andb_true_iff, Nat.eqb_eq. tauto. Qed.
Print Assumptions selective_withdraw_needs_exact_failed_batch.

(* A removed range cannot appear in the failed new batch. Use a neighboring
   installed run only if it is complete and every ordinal is absent from
   the exact new view. Selection does not authorize unlink or release credit. *)
Definition withdraw_removed (current failed : nat) owned complete
    (present : nat -> bool) (run : list nat) :=
  (current =? failed) && owned && complete && forallb (fun q => negb (present q)) run.

Theorem removed_withdraw_requires_exact_absent_run current failed owned complete present run :
  withdraw_removed current failed owned complete present run = true ->
  current = failed /\ owned = true /\ complete = true /\
  (forall q, In q run -> present q = false).
Proof.
  unfold withdraw_removed. rewrite !andb_true_iff, Nat.eqb_eq, forallb_forall.
  intros (((E & O) & C) & A). repeat split; auto.
  intros q I. specialize (A q I). now apply negb_true_iff in A.
Qed.
Print Assumptions removed_withdraw_requires_exact_absent_run.

Definition withdraw_remaining owns current installed removed_at :=
  quota_withdraw owns current installed &&
  match removed_at with Some failed => negb (current =? failed) | None => true end.

Theorem removed_run_retry_keeps_remaining owns current installed :
  withdraw_remaining owns current installed (Some current) = false.
Proof. unfold withdraw_remaining. now rewrite Nat.eqb_refl, andb_false_r. Qed.
Print Assumptions removed_run_retry_keeps_remaining.

(* The accepted prefix contains verified placements, not just logical row
   numbers or frame hashes. A growth refusal neither installs a partial view
   nor relinquishes pins on the already installed prefix. *)
Definition preserve_growth (local : bool) (current failed : nat)
    (installed accepted : list nat) : Prop :=
  local = true /\ current = failed /\ installed <> nil /\
  firstn (List.length installed) accepted = installed.

Theorem growth_refusal_keeps_exact_accepted_prefix local current failed installed accepted :
  preserve_growth local current failed installed accepted ->
  exists suffix, accepted = installed ++ suffix.
Proof.
  intros (_ & _ & _ & E). exists (skipn (List.length installed) accepted).
  pose proof (firstn_skipn (List.length installed) accepted) as P.
  now rewrite E in P.
Qed.
Print Assumptions growth_refusal_keeps_exact_accepted_prefix.

(* To resume an allocation retry, every accepted pin must already be held
   by the installed view. The shorter-prefix case may preserve the installed
   view, but must drop the plan's extra pins before it retries. *)
Definition resume_growth (local : bool) (current failed : nat)
    (installed accepted : list nat) : Prop :=
  preserve_growth local current failed installed accepted /\
  List.length accepted = List.length installed.

Theorem growth_retry_adds_no_pack_pins local current failed installed accepted :
  resume_growth local current failed installed accepted -> accepted = installed.
Proof.
  intros ((_ & _ & _ & P) & L). rewrite <- L, firstn_all in P. exact P.
Qed.

Theorem growth_retry_cannot_cross_root local current failed installed accepted :
  current <> failed -> ~ resume_growth local current failed installed accepted.
Proof. intros N ((_ & E & _) & _). contradiction. Qed.
Print Assumptions growth_retry_adds_no_pack_pins.
Print Assumptions growth_retry_cannot_cross_root.

Theorem superseded_refusal_can_free_stale_copy refused current installed now deadline :
  refused <> current -> installed <> current ->
  capacity_waits refused current now deadline = false /\
    quota_withdraw true current installed = true.
Proof.
  intros R I. split.
  - apply Nat.eqb_neq in R. unfold capacity_waits. now rewrite R.
  - unfold quota_withdraw. simpl. now rewrite negb_true_iff, Nat.eqb_neq.
Qed.

(* The online worker may advance past a confirmed retirement, but must
   not keep writing after losing proof of custody or durability. *)
Inductive retire_result := NoCandidate | Confirmed | MissingName | Conflict | FailedSync.
Inductive follow_action := Stage | Account | Stop.
Definition next_follow r :=
  match r with NoCandidate => Stage | Confirmed => Account | _ => Stop end.

Theorem unconfirmed_retirement_stops_follow r :
  r <> NoCandidate -> r <> Confirmed -> next_follow r = Stop.
Proof. destruct r; simpl; intuition. Qed.

Theorem only_confirmed_retirement_is_accounted r :
  next_follow r = Account -> r = Confirmed.
Proof. destruct r; discriminate || reflexivity. Qed.

(* The Linux credential operation reports whether local pack writes can start.
   A successful operation changes the worker only; kernel quota enforcement
   and operator configuration are outside this model. *)
Inductive restriction := AlreadyRestricted | DropSucceeded | DropFailed | GetFailed.
Definition local_pack_writer (result : restriction) (carrier : bool) :=
  (match result with AlreadyRestricted | DropSucceeded => true | _ => false end, carrier).
Theorem local_pack_writes_require_restriction result carrier :
  fst (local_pack_writer result carrier) = true ->
  result = AlreadyRestricted \/ result = DropSucceeded.
Proof. destruct result; simpl; intuition discriminate. Qed.
Theorem failed_worker_restriction_preserves_carrier failure carrier :
  failure = DropFailed \/ failure = GetFailed ->
  local_pack_writer failure carrier = (false, carrier).
Proof. intros [-> | ->]; reflexivity. Qed.

Inductive check := SameInode | SoleLink | ExactSize | HeaderIdentity.
Definition required := [SameInode;SoleLink;ExactSize;HeaderIdentity].
Definition allowed (holds:check->bool) := forallb holds required.
Theorem exact_unlink holds : allowed holds=true <-> forall c,holds c=true.
Proof. unfold allowed;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
(* Original fd stays live through the cut; creator identity, exclusive local
   directory custody, Arc last-drop semantics and syscall results are trusted. *)
Local Open Scope string_scope.
Definition rustcheck c := match c with SameInode=>"same"|SoleLink=>"sole"|ExactSize=>"exact"|HeaderIdentity=>"header_ok()?" end.
Definition guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "pack_unlink_guard" Eval vm_compute in guard.

(* Linux opens read-only custody through the live stage fd before linking.
   Failure creates no name. After link, the same inode stays pinned with no
   write access; sync or readback failure can enqueue it but cannot serve it. *)
Definition seal_custody (read_pin linked verified : bool) : option life :=
  if read_pin && linked then Some (if verified then Live 0 else Queued) else None.
Theorem seal_custody_requires_prelink_pin linked verified :
  seal_custody false linked verified = None.
Proof. reflexivity. Qed.
Theorem linked_read_pin_survives_failed_verification :
  seal_custody true true false = Some Queued.
Proof. reflexivity. Qed.

(* After the checked unlink request returns EROFS, the inode is still
   linked; retry rechecks eligibility, unlike post-unlink sync retry. *)
Definition unlink_result s exact readonly :=
  match s with
  | Queued => if exact && negb readonly then Unlinked else Queued
  | other => other
  end.
Theorem readonly_unlink_keeps_candidate exact :
  unlink_result Queued exact true = Queued.
Proof. destruct exact; reflexivity. Qed.
Theorem retry_unlink_still_checks_current_inode exact readonly :
  unlink_result Queued exact readonly = Unlinked -> exact = true /\ readonly = false.
Proof. destruct exact, readonly; simpl; intuition discriminate. Qed.
Print Assumptions seal_custody_requires_prelink_pin.
Print Assumptions linked_read_pin_survives_failed_verification.
Print Assumptions readonly_unlink_keeps_candidate.
Print Assumptions retry_unlink_still_checks_current_inode.

(* The marker and the original inode's charge must both match before
   a new unlink. Sync can settle an unlink that already happened. These
   checks observe the quota policy; they do not fence external edits. *)
Inductive retirement_effect := NoEdit | UnlinkThenSync | SyncOnly.
Definition retirement_effect_for (unlinked exact same_owner same_charge : bool) :=
  if unlinked then SyncOnly
  else if exact && same_owner && same_charge then UnlinkThenSync else NoEdit.

Theorem changed_owner_issues_no_unlink exact charge :
  retirement_effect_for false exact false charge = NoEdit.
Proof. destruct exact; reflexivity. Qed.

Theorem changed_charge_issues_no_unlink exact owner :
  retirement_effect_for false exact owner false = NoEdit.
Proof. destruct exact, owner; reflexivity. Qed.

Theorem post_unlink_retry_edits_no_name exact same_owner same_charge :
  retirement_effect_for true exact same_owner same_charge = SyncOnly.
Proof. reflexivity. Qed.

Print Assumptions changed_owner_issues_no_unlink.
Print Assumptions changed_charge_issues_no_unlink.
Print Assumptions post_unlink_retry_edits_no_name.

(* On the same filesystem a foreign project contributes to the shared
   group, not to the exact dataset project. Checks are on the allocated
   inode; a rejected candidate retains no budget for an extent. *)
Definition two_disk_limits project shared bytes project_max group_max :=
  Nat.leb (project + bytes) project_max && Nat.leb (shared + bytes) group_max.

Theorem admitted_extent_fits_both_limits project shared bytes project_max group_max :
  two_disk_limits project shared bytes project_max group_max = true ->
  project + bytes <= project_max /\ shared + bytes <= group_max.
Proof.
  unfold two_disk_limits. rewrite andb_true_iff, !Nat.leb_le. auto.
Qed.

Theorem foreign_project_cannot_replace_shared_credit project shared bytes project_max group_max :
  group_max < shared + bytes ->
  two_disk_limits project shared bytes project_max group_max = false.
Proof.
  unfold two_disk_limits. intros full.
  apply Nat.leb_gt in full. now rewrite full, andb_false_r.
Qed.

Print Assumptions admitted_extent_fits_both_limits.
Print Assumptions foreign_project_cannot_replace_shared_credit.

(* The backing filesystem is absent from the shared node accounting. Both
   owners must hold disjoint ranges even when their disk quotas differ. *)
Theorem local_pack_and_peer_extent_fit limit pack_start pack_pages peer_start peer_pages :
  node_ranges 0 limit [(pack_start, pack_pages); (peer_start, peer_pages)] ->
  pack_pages + peer_pages <= limit.
Proof. intro both. apply node_ranges_fit in both. cbn in both. lia. Qed.

Print Assumptions local_pack_and_peer_extent_fit.
