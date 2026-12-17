(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Inputs to the mounted chunk reader. The strict current receipt read has
   checked the attached target's copy, length and digest. In the mismatch
   path, Pool separately checks durable lifecycle and historical receipts;
   the filesystem still checks the expected chunk checksum and identity. *)
Record ReadEvidence := {
  exact_missing_rebuild : bool;
  successor_matches_candidate : bool;
  exact_predecessor_receipt : bool;
  same_receipted_payload : bool;
  strict_current_read : bool;
  chunk_matches_manifest : bool
}.

Definition accept (expected observed : nat) (e : ReadEvidence) : bool :=
  negb (expected =? 0) && strict_current_read e && chunk_matches_manifest e &&
  ((expected =? observed) ||
    ((expected <? observed) && exact_missing_rebuild e &&
      successor_matches_candidate e && exact_predecessor_receipt e &&
      same_receipted_payload e)).

Theorem no_read_without_strict_authority_and_manifest : forall expected observed e,
  accept expected observed e = true ->
  expected <> 0 /\ strict_current_read e = true /\ chunk_matches_manifest e = true.
Proof.
  intros expected observed e H. unfold accept in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[Hnz Hread] Hchunk] _].
  apply negb_true_iff, Nat.eqb_neq in Hnz. auto.
Qed.

Theorem ordinary_read_requires_exact_generation : forall expected observed e,
  exact_missing_rebuild e = false ->
  accept expected observed e = true -> expected = observed.
Proof.
  intros expected observed e Hmode H. unfold accept in H.
  rewrite Hmode in H. repeat rewrite andb_false_r in H. rewrite orb_false_r in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[ _ _] _] Hsame]. now apply Nat.eqb_eq.
Qed.

Theorem advanced_generation_requires_the_exact_same_payload_transition :
  forall expected observed e, expected <> observed -> accept expected observed e = true ->
  expected < observed /\ exact_missing_rebuild e = true /\
  successor_matches_candidate e = true /\ exact_predecessor_receipt e = true /\
  same_receipted_payload e = true.
Proof.
  intros expected observed e Hneq H. unfold accept in H.
  apply Nat.eqb_neq in Hneq. rewrite Hneq, orb_false_l in H.
  repeat rewrite andb_true_iff in H.
  destruct H as [_ [[[[Hnew Hmode] Hcandidate] Hreceipt] Hbytes]].
  apply Nat.ltb_lt in Hnew. auto.
Qed.

Theorem verified_rebuild_prefix_can_serve_the_manifest : forall expected observed,
  0 < expected < observed ->
  accept expected observed
    {| exact_missing_rebuild := true; successor_matches_candidate := true;
       exact_predecessor_receipt := true; same_receipted_payload := true;
       strict_current_read := true; chunk_matches_manifest := true |} = true.
Proof.
  intros expected observed [Hnonzero Hnew]. unfold accept; simpl.
  assert (Hnz : (expected =? 0) = false) by (apply Nat.eqb_neq; lia).
  apply Nat.ltb_lt in Hnew. rewrite Hnz, Hnew. simpl. now rewrite orb_true_r.
Qed.

Print Assumptions no_read_without_strict_authority_and_manifest.
Print Assumptions ordinary_read_requires_exact_generation.
Print Assumptions advanced_generation_requires_the_exact_same_payload_transition.
Print Assumptions verified_rebuild_prefix_can_serve_the_manifest.

(* The recovery-only owner retains the authenticated source allocation. A
   prepared candidate alone is not a new selection; only an exact, durable
   candidate and a committed pair of receipts can select the new roster. *)
Inductive CopyStage := SourceOnly | CandidateSynced | PairSelected.
Definition prepare_copy (s : CopyStage) (source_exact candidate_synced : bool) :=
  match s with
  | SourceOnly => if source_exact && candidate_synced then CandidateSynced else SourceOnly
  | _ => s
  end.
Definition select_copy (s : CopyStage) (receipts_committed : bool) :=
  match s with
  | CandidateSynced => if receipts_committed then PairSelected else CandidateSynced
  | _ => s
  end.
Theorem retaining_source_selects_only_a_verified_durable_pair : forall a b c,
  select_copy (prepare_copy SourceOnly a b) c = PairSelected <->
    a = true /\ b = true /\ c = true.
Proof. intros [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions retaining_source_selects_only_a_verified_durable_pair.

(* A root shadowed by a newer unselected append may be copied only from
   the exact predecessor of the selected receipt, not from the new append.
   Authentication of the selected receipt and payload is an input. *)
Definition hidden_source old_receipt latest_root physical_root exact : bool :=
  (old_receipt <? latest_root) && (S physical_root =? old_receipt) && exact.

Theorem hidden_source_rejects_the_unselected_birth : forall receipt latest from exact,
  hidden_source receipt latest from exact = true -> from < receipt < latest /\ exact = true.
Proof.
  intros receipt latest from exact H. unfold hidden_source in H.
  repeat rewrite andb_true_iff in H. destruct H as [[Hlt Hborn] Hexact].
  apply Nat.ltb_lt in Hlt. apply Nat.eqb_eq in Hborn.
  split; [lia | exact Hexact].
Qed.

Theorem restored_source_must_be_synced_before_receipts : forall a b c d,
  select_copy (prepare_copy SourceOnly (a && b) c) d = PairSelected <->
    a = true /\ b = true /\ c = true /\ d = true.
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.

Print Assumptions hidden_source_rejects_the_unselected_birth.
Print Assumptions restored_source_must_be_synced_before_receipts.

(* The selected physical frame, parent and clear-versus-virgin distinction
   come from raw Store authority. The successor is already tied to the
   active replacement epoch, roster and exact earlier payload digest. *)
Module SplitRootReceipt.
Inductive Choice := Virgin | Old | ExtendsOld | FirstOnCandidate | Other.
Inductive Write := NoWrite | ToSurvivor | ToCandidate.

Definition finish source candidate exact_roster exact_roots :=
  if exact_roster && exact_roots then
    match source, candidate with
    | ExtendsOld, Virgin => ToCandidate
    | Old, FirstOnCandidate => ToSurvivor
    | _, _ => NoWrite
    end
  else NoWrite.

Theorem repairs_only_the_lagging_exact_copy : forall s c r p,
  (finish s c r p = ToCandidate <->
    s = ExtendsOld /\ c = Virgin /\ r = true /\ p = true) /\
  (finish s c r p = ToSurvivor <->
    s = Old /\ c = FirstOnCandidate /\ r = true /\ p = true).
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.

Theorem no_new_selection_from_two_unselected_copies : forall r p,
  finish Old Virgin r p = NoWrite.
Proof. intros [] []; reflexivity. Qed.

Print Assumptions repairs_only_the_lagging_exact_copy.
Print Assumptions no_new_selection_from_two_unselected_copies.
End SplitRootReceipt.



(* Completion is historical status, not an active handoff. A writer may use
   the normal full-pair checkpoint only on the committed successor roster. *)
Definition completed_roster (complete stable successor fenced : bool) :=
  complete && stable && successor && negb fenced.
Theorem incomplete_rosters_do_not_checkpoint : forall c s r f,
  completed_roster c s r f = true <-> c = true /\ s = true /\ r = true /\ f = false.
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions incomplete_rosters_do_not_checkpoint.

(* Only the surviving member can nominate a root from the immediately
   preceding pair. The selected, strictly verified root names candidates;
   a nomination cannot make an object outside that history reclaimable or
   release anything still reachable in the live or pinned graph. *)
Definition historical_nomination (complete survivor prior_pair selected verified : bool) :=
  complete && survivor && prior_pair && selected && verified.
Definition may_retire_from_predecessor (nomination named protected : bool) :=
  nomination && named && negb protected.
Theorem predecessor_nomination_never_overrides_protection : forall c s p a v n r,
  may_retire_from_predecessor (historical_nomination c s p a v) n r = true <->
    c = true /\ s = true /\ p = true /\ a = true /\ v = true /\ n = true /\ r = false.
Proof. intros [] [] [] [] [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions predecessor_nomination_never_overrides_protection.

(* The normal immutable omission requires at most one birth per slot. The
   completed rebuild leaves one additional receipt, not another payload. The
   checker supplies strict frame/replay, both rosters and equal payload; the
   owner supplies an unreachable name with no protected birth. The inventory
   may erase precisely these births, not arbitrary history under their keys. *)
From Coq Require Import List.
Import ListNotations.
Definition retained_source_inventory (payload receipts : list nat)
    (current_body current_copy : nat) (verified free : bool) :=
  match payload, receipts with
  | [b], [p; s] => verified && free && (b =? current_body) && (s =? current_copy)
                    && (b <? p) && (p <? s)
  | _, _ => false
  end.
Theorem retained_source_omits_only_the_checked_births : forall bodies copies b s v free,
  retained_source_inventory bodies copies b s v free = true ->
  exists p, bodies = [b] /\ copies = [p;s] /\ b < p < s /\ v = true /\ free = true.
Proof.
  intros bodies copies b s v free.
  destruct bodies as [|body [|? ?]], copies as [|old [|cur [|? ?]]]; simpl; try discriminate.
  repeat rewrite andb_true_iff. intros [[[[[V F] B] S] L] R].
  apply Nat.eqb_eq in B, S; apply Nat.ltb_lt in L, R. subst. exists old; auto.
Qed.
Print Assumptions retained_source_omits_only_the_checked_births.

(* A selected hold on either member excludes the subject from both plans.
   If one copy is already absent, its selected inventory must authenticate
   the missing receipt before the other member may omit its copy. *)
Definition mirror_release (held_left held_right peer_present omission_verified : bool) :=
  negb (held_left || held_right) && (peer_present || omission_verified).
Theorem mirror_release_requires_both_free l r p v :
  mirror_release l r p v = true <-> l = false /\ r = false /\ (p = true \/ v = true).
Proof. destruct l,r,p,v; simpl; intuition discriminate. Qed.
Print Assumptions mirror_release_requires_both_free.

(* A deferred file nomination is not evidence that the file queue can be
   acknowledged. A deferred named nomination also retains its entire ancestry:
   one unproved name vetoes a plan even when all other names were checked. *)
Inductive checkpoint_observation := LiveChecked | PriorRetirement | DeferredHistory.
Definition handles_name o := match o with DeferredHistory => false | _ => true end.
Definition completes_file o left right :=
  match o with LiveChecked => left && right | _ => false end.
Theorem deferred_name_vetoes_plan observations :
  In DeferredHistory observations -> forallb handles_name observations = false.
Proof. induction observations as [|x xs IH]; simpl; [tauto|]. intros [H|H];
  [subst; reflexivity|rewrite (IH H), andb_false_r; reflexivity]. Qed.
Theorem completed_file_requires_both_inventories o l r : completes_file o l r = true ->
  o = LiveChecked /\ l = true /\ r = true.
Proof. destruct o,l,r; simpl; intuition discriminate. Qed.
Print Assumptions deferred_name_vetoes_plan.
Print Assumptions completed_file_requires_both_inventories.

(* Quiet, busy and refused members all lack a ready inventory. If both
   still have a named object, plan both omissions before either write.
   A cut between selectors still needs the durable omission witness. *)
Definition admit_named_quotes (shared ready_left ready_right : bool) :=
  negb shared || (ready_left && ready_right).
Theorem refused_peer_preserves_shared_name l r :
  l = false \/ r = false -> admit_named_quotes true l r = false.
Proof. destruct l,r; simpl; intuition discriminate. Qed.
Theorem prior_split_does_not_veto_peer l r :
  admit_named_quotes false l r = true.
Proof. reflexivity. Qed.
Theorem shared_name_requires_ready_pair l r :
  admit_named_quotes true l r = true <-> l = true /\ r = true.
Proof. apply andb_true_iff. Qed.
Print Assumptions refused_peer_preserves_shared_name.
Print Assumptions prior_split_does_not_veto_peer.
Print Assumptions shared_name_requires_ready_pair.

(* One off-owner candidate batch. A binding represents the exact Pool,
   predecessor selection, candidate, topology and reserved range. Its equality
   abstracts the exact match, not a hash or generation alone. Bindings are
   ordered by a non-reused in-process custody epoch. A sealed job has returned
   worker custody after verifying the candidate barrier and bytes. Only the
   publisher can change visible authority. A cut does not release an old
   provider: recovery must establish terminal custody and select the roster
   using the existing durable protocol before reusing a range. *)
Module DetachedCandidateBatch.
Inductive Job := Idle | Copying (binding : nat) | Sealed (binding : nat).
Record Owner := owner {
  current_binding : nat;
  successor_selected : bool;
  predecessor_pin : bool;
  candidate_job : Job
}.

Inductive LocalStep : Owner -> Owner -> Prop :=
| reserve binding pin :
    LocalStep (owner binding false pin Idle) (owner binding false pin (Copying binding))
| pin_predecessor binding job :
    LocalStep (owner binding false false job) (owner binding false true job)
| drop_pin binding selected job :
    LocalStep (owner binding selected true job) (owner binding selected false job)
| seal binding pin :
    LocalStep (owner binding false pin (Copying binding)) (owner binding false pin (Sealed binding))
| release_failed_copy binding pin :
    LocalStep (owner binding false pin (Copying binding)) (owner binding false pin Idle)
| retry binding fresh pin job :
    binding < fresh -> job <> Copying binding ->
    LocalStep (owner binding false pin job) (owner fresh false pin Idle).

Definition rejoin (s : Owner) (exact_pair complete_roots : bool) : option Owner :=
  match candidate_job s with
  | Sealed job =>
      if negb (successor_selected s) && (job =? current_binding s) &&
         exact_pair && complete_roots then
        Some (owner (current_binding s) true (predecessor_pin s) Idle)
      else None
  | _ => None
  end.

Definition retire_predecessor s := successor_selected s && negb (predecessor_pin s).
Definition has_source (s : Owner) := negb (successor_selected s) || predecessor_pin s.
Definition read_source s (strict_expected_receipt verified_payload : bool) :=
  has_source s && strict_expected_receipt && verified_payload.

Definition recover (old_custody_terminal durable_successor_selected : bool) binding :=
  if old_custody_terminal then Some (owner binding durable_successor_selected false Idle) else None.

Theorem local_step_does_not_select before after :
  LocalStep before after -> successor_selected before = successor_selected after.
Proof. now destruct 1. Qed.

Theorem copying_excludes_rebind binding pin after :
  LocalStep (owner binding false pin (Copying binding)) after -> current_binding after = binding.
Proof. inversion 1; subst; simpl; congruence. Qed.

Theorem rejoin_requires_exact_sealed_job s pair roots result :
  rejoin s pair roots = Some result ->
  candidate_job s = Sealed (current_binding s) /\ pair = true /\ roots = true /\
  result = owner (current_binding s) true (predecessor_pin s) Idle.
Proof.
  destruct s as [binding selected pin [| job | job]], selected, pair, roots;
    cbn [rejoin candidate_job successor_selected current_binding predecessor_pin];
    try discriminate; rewrite ?andb_false_r; try discriminate.
  destruct (job =? binding) eqn:E; try discriminate.
  apply Nat.eqb_eq in E; subst job. inversion 1; subst. auto.
Qed.

Theorem stale_completion_cannot_publish expected stale pin pair roots :
  expected <> stale -> rejoin (owner expected false pin (Sealed stale)) pair roots = None.
Proof.
  intro H. cbn [rejoin candidate_job successor_selected current_binding predecessor_pin].
  assert (Nat.eqb stale expected = false) as E by (apply Nat.eqb_neq; congruence).
  now rewrite E.
Qed.

Theorem copying_is_not_read_authority binding pin checked_receipt checked_payload :
  read_source (owner binding false pin (Copying binding)) checked_receipt checked_payload = true
  <-> checked_receipt = true /\ checked_payload = true.
Proof. simpl. apply andb_true_iff. Qed.

Theorem held_predecessor_cannot_be_retired s :
  predecessor_pin s = true -> retire_predecessor s = false.
Proof. unfold retire_predecessor. intros H. now rewrite H, andb_false_r. Qed.

Theorem publication_preserves_an_admitted_source binding :
  let before := owner binding false true (Sealed binding) in
  let after := owner binding true true Idle in
  rejoin before true true = Some after /\ read_source after true true = true /\
  retire_predecessor after = false.
Proof. cbv -[Nat.eqb]. rewrite Nat.eqb_refl. auto. Qed.

Theorem reset_cannot_join_a_volatile_completion terminal selected binding s pair roots :
  recover terminal selected binding = Some s ->
  terminal = true /\ successor_selected s = selected /\ rejoin s pair roots = None.
Proof. destruct terminal; simpl; try discriminate. inversion 1; subst. auto. Qed.

Print Assumptions local_step_does_not_select.
Print Assumptions copying_excludes_rebind.
Print Assumptions rejoin_requires_exact_sealed_job.
Print Assumptions stale_completion_cannot_publish.
Print Assumptions copying_is_not_read_authority.
Print Assumptions held_predecessor_cannot_be_retired.
Print Assumptions publication_preserves_an_admitted_source.
Print Assumptions reset_cannot_join_a_volatile_completion.
End DetachedCandidateBatch.

(* Fresh file-backed inspection alone writes no authority. The opaque
   inspected descriptor is joined by owner, roster and file identity; the
   exact file stamp abstracts freshness under cooperative file custody. *)
Module DetachedBlankInspection.
Record Binding := binding {
  owner_instance : nat;
  predecessor_roster : nat;
  retained_inode : nat;
  inode_stamp : nat
}.
Definition binding_eq (a b : Binding) : bool :=
  (owner_instance a =? owner_instance b) &&
  (predecessor_roster a =? predecessor_roster b) &&
  (retained_inode a =? retained_inode b) &&
  (inode_stamp a =? inode_stamp b).

Definition scan_result (b : Binding) (blank : bool) :=
  if blank then Some b else None.
Definition admit (expected : Binding) (scanned : option Binding)
    (mounted_fence_open fresh : bool) :=
  match scanned with
  | Some b => binding_eq b expected && mounted_fence_open && fresh
  | None => false
  end.

Theorem admitted_inspection_has_exact_binding expected scanned open fresh :
  admit expected scanned open fresh = true ->
  scanned = Some expected /\ open = true /\ fresh = true.
Proof.
  unfold admit.
  destruct scanned as [actual|]; try discriminate.
  intros H. apply andb_true_iff in H as [H Hfresh].
  apply andb_true_iff in H as [H Hopen].
  destruct actual as [o r i s], expected as [O R I S].
  unfold binding_eq in H. simpl in H.
  apply andb_true_iff in H as [H Hs].
  apply andb_true_iff in H as [H Hi].
  apply andb_true_iff in H as [Ho Hr].
  apply Nat.eqb_eq in Ho, Hr, Hi, Hs. subst. auto.
Qed.

Corollary swapped_inode_cannot_admit expected inspected open fresh :
  retained_inode expected <> retained_inode inspected ->
  admit expected (Some inspected) open fresh = false.
Proof.
  intro H. destruct (admit expected (Some inspected) open fresh) eqn:E; auto.
  apply admitted_inspection_has_exact_binding in E as [same _].
  injection same as equal. subst. exfalso. apply H. reflexivity.
Qed.
End DetachedBlankInspection.

(* An already durable private payload may replace the same payload's
   durability barrier, not the receipt readback or the roster seal. *)
Module CandidatePayloadFrontier.
Definition reuse (same_job same_medium exact_readback : bool) (birth sealed : nat) :=
  same_job && same_medium && exact_readback && (birth <? sealed).

Theorem reuse_requires_a_closed_birth job medium bytes birth seal :
  reuse job medium bytes birth seal = true ->
  job = true /\ medium = true /\ bytes = true /\ birth < seal.
Proof.
  unfold reuse. intros H.
  apply andb_true_iff in H as [H Hbirth].
  apply andb_true_iff in H as [H Hbytes].
  apply andb_true_iff in H as [Hjob Hmedium].
  apply Nat.ltb_lt in Hbirth. auto.
Qed.

Theorem append_after_seal_needs_its_own_barrier birth seal :
  seal <= birth -> reuse true true true birth seal = false.
Proof.
  intro H. simpl. now apply Nat.ltb_ge.
Qed.
End CandidatePayloadFrontier.

(* Proposed publication boundary, not a model of Linux scheduling or an
   assertion that the current publisher provides these read grants. *)
Module PredecessorPublicationView.
Inductive View := Predecessor | Successor | Fenced.
Inductive Cut := ReceiptPrefix | RootsPrepared | SelectionUncertain | VerifiedSuccessor.

Definition recover (c : Cut) : View :=
  match c with
  | ReceiptPrefix | RootsPrepared => Predecessor
  | SelectionUncertain => Fenced
  | VerifiedSuccessor => Successor
  end.

Record Quote := {
  root_id : nat;
  member_id : nat;
  payload_birth : nat;
  receipt_birth : nat
}.

Definition same_quote (q r : Quote) : bool :=
  Nat.eqb (root_id q) (root_id r) && Nat.eqb (member_id q) (member_id r)
  && Nat.eqb (payload_birth q) (payload_birth r)
  && Nat.eqb (receipt_birth q) (receipt_birth r).

Definition admit (view : View) (authority observed : Quote) (verified pinned : bool) :=
  match view with
  | Predecessor => same_quote authority observed && verified && pinned
  | Successor | Fenced => false
  end.

Definition can_reuse (view : View) (live_pins : nat) :=
  match view with
  | Successor => Nat.eqb live_pins 0
  | Predecessor | Fenced => false
  end.

Theorem no_mixed_predecessor_admission c q r verified pinned :
  admit (recover c) q r verified pinned = true ->
  recover c = Predecessor /\ q = r /\ verified = true /\ pinned = true.
Proof.
  destruct c; simpl; try discriminate; unfold same_quote;
    intros H; repeat rewrite andb_true_iff in H;
    destruct H as [[[[[Hr Hm] Hp] Hb] Hv] Hl];
    apply Nat.eqb_eq in Hr; apply Nat.eqb_eq in Hm;
    apply Nat.eqb_eq in Hp; apply Nat.eqb_eq in Hb;
    destruct q, r; simpl in *; subst; auto.
Qed.

Theorem receipt_prefix_and_prepared_roots_use_the_same_view q r verified pinned :
  admit (recover ReceiptPrefix) q r verified pinned =
  admit (recover RootsPrepared) q r verified pinned.
Proof. reflexivity. Qed.

Theorem reuse_requires_verified_successor_and_no_readers c pins :
  can_reuse (recover c) pins = true -> c = VerifiedSuccessor /\ pins = 0.
Proof.
  destruct c; simpl; try discriminate. intro H.
  apply Nat.eqb_eq in H. auto.
Qed.
(* Pick a quote from the history of the retained survivor, not the current
   index. The frontier is exclusive and is captured before a private writer
   can publish successor frames. For ordinary data, the receipt follows its
   payload. Namespace and manifest authentication provide an expected quote;
   a frontier alone does not authenticate a root, record, or receipt. *)
Definition in_predecessor_history frontier (q : Quote) : bool :=
  (payload_birth q <? receipt_birth q) && (receipt_birth q <? frontier).

Definition admit_historical c frontier expected observed frames_checked lease :=
  in_predecessor_history frontier observed &&
  admit (recover c) expected observed frames_checked lease.

Theorem admitted_history_precedes_writer c frontier expected observed checked lease :
  admit_historical c frontier expected observed checked lease = true ->
  observed = expected /\ payload_birth observed < receipt_birth observed /\
  receipt_birth observed < frontier /\ checked = true /\ lease = true.
Proof.
  unfold admit_historical, in_predecessor_history.
  rewrite !andb_true_iff. intros [[Hp Hr] Ha].
  apply Nat.ltb_lt in Hp. apply Nat.ltb_lt in Hr.
  apply no_mixed_predecessor_admission in Ha as [_ [Heq [Hv Hl]]].
  auto.
Qed.

Theorem writer_append_cannot_supply_a_predecessor_birth c frontier expected observed checked lease :
  frontier <= receipt_birth observed ->
  admit_historical c frontier expected observed checked lease = false.
Proof.
  intros Hlater. destruct (admit_historical c frontier expected observed checked lease) eqn:H; auto.
  apply admitted_history_precedes_writer in H as [_ [_ [Hbound _]]]. lia.
Qed.

(* Close read admission before attempting a selector or a reclaim transition
   that cannot preserve predecessor allocations. Already admitted readers
   keep their leases; closing admission is not permission to reuse ranges. *)
Theorem close_before_uncertain_selection frontier expected observed checked lease pins :
  admit_historical SelectionUncertain frontier expected observed checked lease = false /\
  can_reuse (recover SelectionUncertain) pins = false.
Proof.
  unfold admit_historical. simpl. now rewrite andb_false_r.
Qed.

(* The caller closes admission before waiting for raw leases. There are
   two shared physical slots, not a drain request per object. A completion
   step is an event: this does not put a wall-clock bound on device I/O. *)
Definition acquire open pins : option nat :=
  if open && (pins <? 2) then Some (S pins) else None.
Definition complete pins := Nat.pred pins.

Theorem no_replenishment_during_drain pins : acquire false pins = None.
Proof. reflexivity. Qed.

Theorem shared_admission_preserves_capacity open pins next :
  acquire open pins = Some next -> next <= 2.
Proof.
  unfold acquire. destruct (open && (pins <? 2)) eqn:H; try discriminate.
  apply andb_true_iff in H as [_ H]. apply Nat.ltb_lt in H.
  inversion 1. lia.
Qed.

Theorem at_most_two_completions_drain_closed_admission pins :
  pins <= 2 -> complete (complete pins) = 0.
Proof.
  intros H. destruct pins as [|[|[|pins]]]; simpl; auto; lia.
Qed.

Print Assumptions no_replenishment_during_drain.
Print Assumptions shared_admission_preserves_capacity.
Print Assumptions at_most_two_completions_drain_closed_admission.
Print Assumptions admitted_history_precedes_writer.
Print Assumptions writer_append_cannot_supply_a_predecessor_birth.
Print Assumptions close_before_uncertain_selection.
(* Read-only close does not acknowledge a storage write. It may release
   session-local locks without entering the publisher, but its no-op FLUSH
   must still have a live admission and an exact handle. External fencing
   must remain on the ordinary path unless it is represented in the view. *)
Definition readonly_close open local valid fenced :=
  open && local && valid && negb fenced.

Theorem readonly_close_needs_live_local_handle open local valid fenced :
  readonly_close open local valid fenced = true ->
  open = true /\ local = true /\ valid = true /\ fenced = false.
Proof.
  unfold readonly_close. rewrite !andb_true_iff.
  intros [[[Ho Hl] Hv] Hf]. apply negb_true_iff in Hf. auto.
Qed.
Print Assumptions readonly_close_needs_live_local_handle.
(* The writer may seal dependencies while this exact view is selected.
   Canonical selection closes admission, even for an equivalent composition.
   Only a strict observation, before any more mutation, can rearm it. A
   changed selection needs a new authority rather than reopening the old one.
   The observation itself and its media barriers are outside this model. *)
Inductive Turn := Preparing (selected : nat) | Selecting | Verified (selected : nat) | Faulted.

Definition may_serve turn captured :=
  match turn with
  | Preparing selected => Nat.eqb selected captured
  | Selecting | Verified _ | Faulted => false
  end.

Definition rearm turn observed :=
  match turn with
  | Verified selected => if Nat.eqb selected observed then Preparing observed else Faulted
  | _ => Faulted
  end.

Theorem no_reads_during_selection_or_fault captured :
  may_serve Selecting captured = false /\ may_serve Faulted captured = false.
Proof. auto. Qed.

Theorem rearm_only_serves_verified_exact_root turn observed captured :
  may_serve (rearm turn observed) captured = true ->
  turn = Verified observed /\ captured = observed.
Proof.
  destruct turn; simpl; try discriminate.
  destruct (selected =? observed) eqn:H; simpl; try discriminate.
  apply Nat.eqb_eq in H. intros H2. apply Nat.eqb_eq in H2. subst. auto.
Qed.

Theorem verified_replacement_cannot_rearm_predecessor earlier later :
  earlier <> later -> may_serve (rearm (Verified later) later) earlier = false.
Proof.
  intro H. simpl. rewrite Nat.eqb_refl. apply Nat.eqb_neq. auto.
Qed.
Print Assumptions no_reads_during_selection_or_fault.
Print Assumptions rearm_only_serves_verified_exact_root.
Print Assumptions verified_replacement_cannot_rearm_predecessor.
End PredecessorPublicationView.

(* A joined but unpublished roster is not the selected namespace view.
   Refusal can continue the older manifest only after a stable, strictly
   checked pair and exact history, never through an uncertain selection. *)
Definition joined_read_scope read_only pending_old stable_pair fenced mutating :=
  read_only && pending_old && stable_pair && negb fenced && negb mutating.

Theorem joined_read_scope_cannot_authorize_uncertain_or_writable_view
    read_only pending_old stable_pair fenced mutating :
  joined_read_scope read_only pending_old stable_pair fenced mutating = true ->
  read_only = true /\ pending_old = true /\ stable_pair = true /\ fenced = false /\ mutating = false.
Proof.
  unfold joined_read_scope. repeat rewrite andb_true_iff.
  intros [[[[Hr Ho] Hs] Hf] Hm].
  apply negb_true_iff in Hf. apply negb_true_iff in Hm. auto.
Qed.

(* On the explicit cold missing-member retry, the survivor's selected wire
   is already mounted. Repair targets cannot choose the mounted composition.
   The mapping must prove both exact wires and physical parent/bytes; natural
   numbers here represent equality of authenticated wire identities only. *)
Module ColdFallbackRetry.
Inductive Relation := Same | CandidateHasParent | CandidateHasChild | Unrelated.

Definition recover bound stable bytes relation survivor : option nat :=
  match bound, stable, bytes, relation with
  | true, true, true, Same | true, true, true, CandidateHasParent
  | true, true, true, CandidateHasChild => Some survivor
  | _, _, _, _ => None
  end.

Theorem completed_retry_keeps_mounted_authority b s d r survivor selected :
  recover b s d r survivor = Some selected -> selected = survivor.
Proof. destruct b, s, d, r; simpl; congruence. Qed.

Theorem unrelated_choice_never_authorizes_repair b s d survivor :
  recover b s d Unrelated survivor = None.
Proof. destruct b, s, d; reflexivity. Qed.

Theorem repeat_after_candidate_repair b s d r survivor :
  recover b s d r survivor = Some survivor ->
  recover b s d Same survivor = Some survivor.
Proof. destruct b, s, d, r; simpl; congruence. Qed.
Print Assumptions completed_retry_keeps_mounted_authority.
Print Assumptions unrelated_choice_never_authorizes_repair.
Print Assumptions repeat_after_candidate_repair.
End ColdFallbackRetry.

(* An admitted handoff forms the view in an earlier owner turn. Opening
   private media is not permission to change what the reader may return. *)
Module EarlyReadHandoff.
Inductive Turn := Constructing | PrivateCopy (exact : nat) | Joining (exact : nat) | Closed.
Definition admitted t := match t with
  | PrivateCopy exact | Joining exact => Some exact
  | _ => None
  end.
Definition begin_join t observed := match t with
  | PrivateCopy exact => if Nat.eqb observed exact then Joining exact else Closed
  | _ => Closed
  end.
Definition fail (_ : Turn) := Closed.

Theorem joining_can_only_inherit_prior_view t observed exact :
  admitted (begin_join t observed) = Some exact -> admitted t = Some exact.
Proof. destruct t as [|before|prior|]; simpl; try discriminate. destruct (Nat.eqb observed before); simpl; congruence. Qed.
Theorem matching_private_copy_stays_admitted exact :
  admitted (begin_join (PrivateCopy exact) exact) = Some exact.
Proof. simpl; now rewrite Nat.eqb_refl. Qed.
Theorem copy_refusal_retires_view t : admitted (fail t) = None.
Proof. reflexivity. Qed.
Print Assumptions joining_can_only_inherit_prior_view.
Print Assumptions matching_private_copy_stays_admitted.
Print Assumptions copy_refusal_retires_view.
End EarlyReadHandoff.

(* Same-owner re-arm only. Equality tokens abstract exact identities, not
   generation numbers or a hash comparison substituted for a byte check.
   Successful publication is assumed to attest the namespace and envelope
   it staged; the lower receipt/read-lease checks are independent. *)
Module CheckedFallbackPublication.
Record Binding := bind {
  owner_turn : nat; dataset : nat; root_ref : nat; root_bytes : nat;
  namespace_ids : nat; envelope : nat
}.

Definition matches (x y : Binding) : bool :=
  Nat.eqb (owner_turn x) (owner_turn y) &&
  Nat.eqb (dataset x) (dataset y) &&
  Nat.eqb (root_ref x) (root_ref y) &&
  Nat.eqb (root_bytes x) (root_bytes y) &&
  Nat.eqb (namespace_ids x) (namespace_ids y) &&
  Nat.eqb (envelope x) (envelope y).

Definition certify (checked_publication : bool) (x : Binding) :=
  if checked_publication then Some x else None.

Definition warm_rearm (witness : option Binding) (observed : Binding)
    (quiescent joined_lease : bool) : option Binding :=
  match witness with
  | Some expected =>
      if matches expected observed && quiescent && joined_lease
      then Some observed else None
  | None => None
  end.

Theorem same_published_binding x y : matches x y = true -> x = y.
Proof.
  destruct x, y. unfold matches; cbn.
  repeat rewrite andb_true_iff. repeat rewrite Nat.eqb_eq.
  intros [[[[[? ?] ?] ?] ?] ?]. subst. reflexivity.
Qed.

Theorem rearm_only_exact_checked_publication published x y quiet lease v :
  warm_rearm (certify published x) y quiet lease = Some v ->
  published = true /\ x = y /\ y = v /\ quiet = true /\ lease = true.
Proof.
  destruct published; cbn; try discriminate.
  destruct (matches x y && quiet && lease) eqn:ok; try discriminate.
  intros [= <-]. repeat rewrite andb_true_iff in ok.
  destruct ok as [[Heq Hq] Hl]. apply same_published_binding in Heq. auto.
Qed.

Theorem no_witness_on_uncertain_publish x y quiet lease :
  warm_rearm (certify false x) y quiet lease = None.
Proof. reflexivity. Qed.

Theorem cold_or_replaced_owner_cannot_reuse x y quiet lease :
  owner_turn x <> owner_turn y ->
  warm_rearm (certify true x) y quiet lease = None.
Proof.
  intro H. destruct (warm_rearm (certify true x) y quiet lease) eqn:E; auto.
  apply rearm_only_exact_checked_publication in E. destruct E as [_ [Heq _]].
  subst. contradiction.
Qed.
Print Assumptions rearm_only_exact_checked_publication.
Print Assumptions no_witness_on_uncertain_publish.
Print Assumptions cold_or_replaced_owner_cannot_reuse.
End CheckedFallbackPublication.
