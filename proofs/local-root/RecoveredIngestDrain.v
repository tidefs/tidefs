(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* One selected ledger row. [stream] stands for the exact Pool, dataset,
   stream birth and protected roster/policy binding, not a mutable name.
   Each member has its own bounds and recovery-excluded free credit. *)
Record debt := Debt { stream : nat; sequence : nat; finishing : nat }.
Record cut := Cut { cut_stream : nat; through : nat }.
Definition covers d c := (stream d =? cut_stream c) && (sequence d <=? through c).
Definition retire d covered retired collected :=
  covers d covered && covers d retired && collected.

Definition owed (rows : list debt) := fold_right (fun d n => finishing d + n) 0 rows.
Inductive import := Closed | Restored (rows : list debt).

(* [verified] establishes that the rows are all and only the obligations
   under the selected authority, that their prices are valid, and that
   the same selected allocator geometry is still held by this owner. *)
Definition restore verified rows other free :=
  if verified && (other + owed rows <=? free) then Restored rows else Closed.
Definition admits recovered other free request :=
  match recovered with
  | Closed => false
  | Restored rows => other + owed rows + request <=? free
  end.

Theorem admitted_after_reopen_pays_all_drain verified rows other free request :
  admits (restore verified rows other free) other free request = true ->
  verified = true /\ other + owed rows + request <= free.
Proof.
  unfold restore. destruct verified; simpl; [|discriminate].
  destruct (other + owed rows <=? free); simpl; [|discriminate].
  intro H. split; [reflexivity | now apply Nat.leb_le in H].
Qed.

Theorem underfunded_recovery_never_exposes_capacity verified rows other free request :
  free < other + owed rows ->
  admits (restore verified rows other free) other free request = false.
Proof.
  intro H. apply Nat.leb_gt in H. unfold restore. now rewrite H, andb_false_r.
Qed.

Theorem a_matching_sequence_from_another_stream_cannot_retire d covered retired collected :
  stream d <> cut_stream covered \/ stream d <> cut_stream retired ->
  retire d covered retired collected = false.
Proof.
  intros [H|H]; apply Nat.eqb_neq in H; unfold retire, covers;
    rewrite H; cbn; repeat rewrite andb_false_r; reflexivity.
Qed.

Theorem retirement_needs_coverage_retirement_and_custody d covered retired collected :
  retire d covered retired collected = true ->
  stream d = cut_stream covered /\ sequence d <= through covered /\
  stream d = cut_stream retired /\ sequence d <= through retired /\ collected = true.
Proof.
  unfold retire, covers. rewrite !andb_true_iff, !Nat.eqb_eq, !Nat.leb_le. tauto.
Qed.

(* Fresh attempts that leave unreusable occupancy cannot make progress by
   retrying forever. A known, validated birth can lower the residual credit;
   an unverified append charges occupancy without lowering that credit. *)
Definition residual remaining reusable (verified : bool) :=
  if verified then remaining - reusable else remaining.
Definition retry_fits free other attempted remaining reusable verified :=
  other + attempted + residual remaining reusable verified <=? free.

Theorem a_failed_attempt_cannot_refund_finishing_space free other attempted remaining reusable :
  free < other + attempted + remaining ->
  retry_fits free other attempted remaining reusable false = false.
Proof. unfold retry_fits, residual. apply Nat.leb_gt. Qed.

Theorem repeated_fresh_attempts_exhaust_any_fixed_reserve free other remaining size :
  0 < size -> exists tries,
    forall reusable, retry_fits free other (tries * size) remaining reusable false = false.
Proof.
  intro H. exists (S free). intro reusable.
  apply a_failed_attempt_cannot_refund_finishing_space. simpl. nia.
Qed.

Theorem verified_reuse_converts_credit_without_freeing_more free other remaining spent :
  spent <= remaining ->
  retry_fits free other spent remaining spent true = retry_fits free other 0 remaining 0 true.
Proof.
  intro H. unfold retry_fits, residual.
  replace (other + spent + (remaining - spent)) with (other + 0 + (remaining - 0)) by lia.
  reflexivity.
Qed.

Example reopen_protects_the_finishing_space :
  admits (restore true [Debt 1 4 5; Debt 2 4 3] 1 10) 1 10 2 = false /\
  admits (restore true [Debt 1 4 5; Debt 2 4 3] 1 10) 1 10 1 = true.
Proof. split; reflexivity. Qed.

Print Assumptions admitted_after_reopen_pays_all_drain.
Print Assumptions underfunded_recovery_never_exposes_capacity.
Print Assumptions a_matching_sequence_from_another_stream_cannot_retire.
Print Assumptions retirement_needs_coverage_retirement_and_custody.
Print Assumptions a_failed_attempt_cannot_refund_finishing_space.
Print Assumptions repeated_fresh_attempts_exhaust_any_fixed_reserve.
Print Assumptions verified_reuse_converts_credit_without_freeing_more.

(* An assignment identifies one completion, not a range of numbers that
   the next owner may allocate. Exactness includes the signed interval,
   predecessor, closure and physical births (or the reconstruction
   recipe for a torn, still-unselected prepare). *)
Definition can_ack_completion
    assignment_selected generation_excluded funded recoverable_torn : bool :=
  assignment_selected && generation_excluded && funded && recoverable_torn.

Inductive completion_choice := Predecessor | ExactCompletion | Unresolved.
Inductive reentry := Fence | ResumeAssigned | RetirementOnly.

Definition recover_completion
    assignment_exact within_ceiling custody_ended intact repeatable selected :=
  if assignment_exact && within_ceiling && custody_ended then
    match selected with
    | Predecessor => if intact || repeatable then ResumeAssigned else Fence
    | ExactCompletion => RetirementOnly
    | Unresolved => Fence
    end
  else Fence.

Theorem head_needs_a_repeatable_torn_write_path selected excluded funded :
  can_ack_completion selected excluded funded false = false.
Proof. unfold can_ack_completion. now rewrite andb_false_r. Qed.

Theorem ceiling_alone_cannot_resume selected custody intact repeatable :
  recover_completion false true custody intact repeatable selected = Fence.
Proof. reflexivity. Qed.

Theorem covered_completion_only_retires intact repeatable :
  recover_completion true true true intact repeatable ExactCompletion = RetirementOnly.
Proof. reflexivity. Qed.

Theorem reentry_requires_exact_assignment_and_recoverable_predecessor
    exact reserved custody intact repeatable selected :
  recover_completion exact reserved custody intact repeatable selected = ResumeAssigned ->
  exact = true /\ reserved = true /\ custody = true /\ selected = Predecessor /\
    (intact = true \/ repeatable = true).
Proof.
  unfold recover_completion.
  destruct exact, reserved, custody, selected; simpl; try discriminate.
  destruct (intact || repeatable) eqn:H; try discriminate.
  apply orb_true_iff in H. tauto.
Qed.

Print Assumptions head_needs_a_repeatable_torn_write_path.
Print Assumptions ceiling_alone_cannot_resume.
Print Assumptions covered_completion_only_retires.
Print Assumptions reentry_requires_exact_assignment_and_recoverable_predecessor.

(* An observation is bound to the exact open owner and recovered root. The
   owner stands for the admitted member handles, not a path or Pool name. *)
Record open_authority := OpenAuthority { owner : nat; root_birth : nat }.
Definition same_authority a b :=
  (owner a =? owner b) && (root_birth a =? root_birth b).

(* Startup returns the typed bytes and the exact pair checked by the
   same read. A later inventory lookup cannot change that identity. *)
Module ReadSelectedRoot.
Record pair := Pair { payload_birth : nat; receipt_birth : nat; receipt_digest : nat }.
Section Read.
Context {Bytes : Type}.
Definition read_selected (selected : pair) (read_pair : pair -> option Bytes) :=
  match read_pair selected with
  | Some bytes => Some (bytes, selected)
  | None => None
  end.

Theorem typed_bytes_and_identity_share_one_selection selected read_pair bytes identity :
  read_selected selected read_pair = Some (bytes, identity) ->
  identity = selected /\ read_pair selected = Some bytes.
Proof. unfold read_selected. destruct (read_pair selected); intros [= <- <-]; auto. Qed.

Theorem equal_bytes_do_not_substitute_a_later_birth selected newer read_pair (bytes : Bytes) :
  payload_birth newer <> payload_birth selected ->
  read_pair selected = Some bytes -> read_pair newer = Some bytes ->
  read_selected selected read_pair <> Some (bytes, newer).
Proof.
  intros Different _ _.
  intro Result. apply typed_bytes_and_identity_share_one_selection in Result as [E _].
  now apply Different; rewrite E.
Qed.
End Read.
Print Assumptions typed_bytes_and_identity_share_one_selection.
Print Assumptions equal_bytes_do_not_substitute_a_later_birth.
End ReadSelectedRoot.

Module BindFrozenAssignment.
(* Numbers known before the enclosing publication contain no digest of
   its own bytes. [member_scope] includes Pool, member and topology. *)
Record slot := Slot {
  member_scope : nat;
  pool_generation : nat;
  payload_birth : nat;
  receipt_birth : nat
}.
Record selected_root := SelectedRoot {
  position : slot;
  verified_receipt_digest : nat
}.
Record dependency := Dependency { key : nat; birth : nat; content : nat }.
Record located := Located { identity : dependency; offset : nat }.
Record range := Range { start : nat; width : nat }.

Definition same_slot expected observed :=
  (member_scope expected =? member_scope observed) &&
  (pool_generation expected =? pool_generation observed) &&
  (payload_birth expected =? payload_birth observed) &&
  (receipt_birth expected =? receipt_birth observed).

(* [verified] means this selected root actually authenticated the
   assignment bytes. It is not a predicate supplied by those bytes. *)
Definition bind slot_from_assignment observed verified :=
  if verified && same_slot slot_from_assignment (position observed)
  then Some observed else None.

Theorem bind_checks_the_exact_enclosing_slot expected observed verified bound :
  bind expected observed verified = Some bound <->
  bound = observed /\ verified = true /\ expected = position observed.
Proof.
  assert (Exact : same_slot expected (position observed) = true <-> expected = position observed).
  { destruct expected, (position observed). unfold same_slot; simpl.
    rewrite !andb_true_iff, !Nat.eqb_eq. split.
    - intros [[[-> ->] ->] ->]; reflexivity.
    - intros [= -> -> -> ->]; auto. }
  unfold bind. rewrite <- Exact. destruct verified, (same_slot expected (position observed));
    simpl; split; intros H; intuition congruence.
Qed.

Theorem different_containing_birth_refuses expected observed verified :
  payload_birth expected <> payload_birth (position observed) ->
  bind expected observed verified = None.
Proof.
  intros Different. unfold bind, same_slot. apply Nat.eqb_neq in Different.
  rewrite Different, andb_false_r. now destruct verified.
Qed.

Definition same_dependency expected current :=
  (key expected =? key (identity current)) &&
  (birth expected =? birth (identity current)) &&
  (content expected =? content (identity current)).

Theorem relocating_a_verified_dependency_keeps_its_identity expected dep old new :
  same_dependency expected (Located dep old) = same_dependency expected (Located dep new).
Proof. reflexivity. Qed.

Theorem equal_content_at_another_birth_refuses expected current :
  birth expected <> birth (identity current) -> same_dependency expected current = false.
Proof.
  intros Different. unfold same_dependency. apply Nat.eqb_neq in Different.
  now rewrite Different, andb_false_r.
Qed.

Definition reuses_workspace assigned recovered excluded :=
  excluded && (start assigned =? start recovered) && (width assigned =? width recovered).

Theorem retry_requires_the_same_excluded_range assigned recovered excluded :
  reuses_workspace assigned recovered excluded = true -> assigned = recovered /\ excluded = true.
Proof.
  destruct assigned, recovered. unfold reuses_workspace; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[H ->] ->]. auto.
Qed.

Print Assumptions bind_checks_the_exact_enclosing_slot.
Print Assumptions different_containing_birth_refuses.
Print Assumptions relocating_a_verified_dependency_keeps_its_identity.
Print Assumptions equal_content_at_another_birth_refuses.
Print Assumptions retry_requires_the_same_excluded_range.
End BindFrozenAssignment.

Module DependencyReadBudget.
Record credit := Credit { requests : nat; bytes : nat }.
Definition add a b := Credit (requests a + requests b) (bytes a + bytes b).
Definition price := fold_right add (Credit 0 0).

Definition precharge costs budget :=
  let total := price costs in
  if (requests total <=? requests budget) && (bytes total <=? bytes budget)
  then Some (Credit (requests budget - requests total) (bytes budget - bytes total))
  else None.

Theorem admitted_batch_accounts_for_both_coordinates costs budget remaining :
  precharge costs budget = Some remaining -> add (price costs) remaining = budget.
Proof.
  unfold precharge. generalize (price costs). intros [r b]. destruct budget as [rr bb].
  cbn. destruct (r <=? rr) eqn:R, (b <=? bb) eqn:B; try discriminate.
  intro H. inversion H; subst. apply Nat.leb_le in R, B. unfold add; cbn. f_equal; lia.
Qed.

Theorem short_batch_reads_no_dependency costs budget :
  requests budget < requests (price costs) \/ bytes budget < bytes (price costs) ->
  precharge costs budget = None.
Proof.
  intros [R|B]; unfold precharge; [apply Nat.leb_gt in R|apply Nat.leb_gt in B];
    now rewrite R || rewrite B, andb_false_r.
Qed.

Print Assumptions admitted_batch_accounts_for_both_coordinates.
Print Assumptions short_batch_reads_no_dependency.

Theorem graph_handoff_spends_only_remaining_credit startup graph initial remaining final :
  precharge startup initial = Some remaining ->
  precharge graph remaining = Some final ->
  add (price startup) (add (price graph) final) = initial.
Proof.
  intros Started Walked.
  rewrite (admitted_batch_accounts_for_both_coordinates _ _ _ Walked).
  now apply admitted_batch_accounts_for_both_coordinates in Started.
Qed.

Print Assumptions graph_handoff_spends_only_remaining_credit.
End DependencyReadBudget.

Module InspectSelectedDescriptor.
Import BindFrozenAssignment.
Record extent := Extent { extent_bytes : nat; object : dependency }.

Fixpoint mapped_bytes (mapping : list extent) :=
  match mapping with [] => 0 | row :: rest => extent_bytes row + mapped_bytes rest end.

(* Rows start at the prior row's end, and each covers its whole object.
   Reusing an identical object does not add another dependency. The wire
   reader rejects conflicting identities for the same key. *)
Record descriptor := Descriptor {
  enclosing : slot;
  mapping : list extent;
  interval : range;
  workspace : range
}.

Definition dependencies d := map object (mapping d).

(* The selected root names an exact terminal record and stream. The
   authenticated record supplies the only map, not a second list carried
   by the enclosing envelope. Dataset-root identity includes its digest. *)
Record terminal := Terminal {
  terminal_record : nat;
  terminal_stream : nat;
  terminal_base : nat;
  terminal_map : list extent
}.

Definition select_terminal record stream base observed :=
  if (record =? terminal_record observed) && (0 <? stream) &&
     (stream =? terminal_stream observed) && (base =? terminal_base observed)
  then Some (terminal_map observed) else None.

Theorem terminal_coverage_comes_from_the_exact_record record stream base observed rows :
  select_terminal record stream base observed = Some rows ->
  record = terminal_record observed /\ stream = terminal_stream observed /\
  base = terminal_base observed /\ rows = terminal_map observed.
Proof.
  unfold select_terminal. destruct (_ && _ && _ && _) eqn:Checked; try discriminate.
  intros [= <-]. rewrite !andb_true_iff in Checked.
  destruct Checked as [[[R _] S] B]. apply Nat.eqb_eq in R, S, B. auto.
Qed.

Print Assumptions terminal_coverage_comes_from_the_exact_record.

(* Logical lengths are independent of the encoded operand size. Validation
   uses a running offset and an upper bound before admitting each row. *)
Fixpoint logical_end (offset bound : nat) (rows : list extent) : option nat :=
  match rows with
  | [] => Some offset
  | row :: rest =>
      let end_at := offset + extent_bytes row in
      if (0 <? extent_bytes row) && (end_at <=? bound)
      then logical_end end_at bound rest else None
  end.

Theorem logical_rows_are_positive_and_cover_exactly offset bound rows last :
  logical_end offset bound rows = Some last ->
  Forall (fun row => 0 < extent_bytes row) rows /\ last = offset + mapped_bytes rows.
Proof.
  revert offset. induction rows as [|row rest IH]; intros offset H; simpl in *.
  - inversion H. split; [constructor|lia].
  - destruct (_ && _) eqn:Checked; try discriminate.
    apply andb_true_iff in Checked as [Positive _]. apply Nat.ltb_lt in Positive.
    specialize (IH _ H) as [Tail End]. split; [now constructor|lia].
Qed.

Print Assumptions logical_rows_are_positive_and_cover_exactly.

(* Fixed selectors choose a root independently of its append dependencies.
   Replay authenticates only the chosen closure, not any older valid one. *)
Section SelectedClosure.
Context {Root : Type}.
Definition admit_selected_closure (selected : Root) (verify : Root -> bool) :=
  if verify selected then Some selected else None.

Theorem damage_outside_selected_closure_preserves_admission selected before after :
  before selected = after selected ->
  admit_selected_closure selected before = admit_selected_closure selected after.
Proof. unfold admit_selected_closure. now intros ->. Qed.

Theorem damaged_selected_closure_refuses_without_fallback selected older verify :
  verify selected = false -> verify older = true ->
  admit_selected_closure selected verify = None.
Proof. intros Damaged _. unfold admit_selected_closure. now rewrite Damaged. Qed.
End SelectedClosure.

Print Assumptions damage_outside_selected_closure_preserves_admission.
Print Assumptions damaged_selected_closure_refuses_without_fallback.

(* The authenticated predecessor supplies the one landing reservation.
   An observation of free space cannot select a substitute. *)
Section Landing.
Context {Range : Type}.
Definition inspect_landing (named : Range) hold_exact slots_valid disjoint excluded settled :=
  if hold_exact && slots_valid && disjoint && excluded && settled
  then Some named else None.

Theorem inspection_keeps_the_named_excluded_landing named hold slots separate excluded settled observed :
  inspect_landing named hold slots separate excluded settled = Some observed ->
  observed = named /\ hold = true /\ slots = true /\ separate = true /\ excluded = true /\ settled = true.
Proof.
  unfold inspect_landing. destruct (_ && _ && _ && _ && _) eqn:Checked; try discriminate.
  intros [= <-]. rewrite !andb_true_iff in Checked. tauto.
Qed.
End Landing.
Print Assumptions inspection_keeps_the_named_excluded_landing.

Definition complete_mapping d :=
  (0 <? width (interval d)) &&
  forallb (fun row => 0 <? extent_bytes row) (mapping d) &&
  (mapped_bytes (mapping d) =? width (interval d)).

(* The decoder supplies only the record authenticated by the selected
   composition. The observers take their inputs from that record. *)
Definition inspect closed (selected : selected_root) decoded verify_dependencies verify_workspace :=
  match closed, decoded with
  | true, Some d =>
      match bind (enclosing d) selected true with
      | Some _ =>
          if complete_mapping d && verify_workspace (workspace d) && verify_dependencies (dependencies d)
          then Some d else None
      | None => None
      end
  | _, _ => None
  end.

Theorem inspection_uses_the_selected_list_and_range closed selected decoded deps space d :
  inspect closed selected decoded deps space = Some d ->
  closed = true /\ decoded = Some d /\ enclosing d = position selected /\
  deps (dependencies d) = true /\ space (workspace d) = true /\
  mapped_bytes (mapping d) = width (interval d).
Proof.
  destruct closed, decoded as [record|]; simpl; try discriminate.
  destruct (bind (enclosing record) selected true) as [bound|] eqn:H; try discriminate.
  destruct (complete_mapping record && space (workspace record) && deps (dependencies record)) eqn:Checked; try discriminate.
  intros [= <-]. apply bind_checks_the_exact_enclosing_slot in H as [_ [_ Slot]].
  apply andb_true_iff in Checked as [Checked D]. apply andb_true_iff in Checked as [Cover S].
  unfold complete_mapping in Cover. apply andb_true_iff in Cover as [_ Bytes].
  apply Nat.eqb_eq in Bytes. tauto.
Qed.

Theorem every_mapped_object_is_a_dependency d row :
  In row (mapping d) -> In (object row) (dependencies d).
Proof. unfold dependencies. apply in_map. Qed.

Theorem no_extra_dependency d dep :
  In dep (dependencies d) -> exists row, In row (mapping d) /\ dep = object row.
Proof. unfold dependencies. rewrite in_map_iff. intros [row [E H]]. now exists row. Qed.

Print Assumptions inspection_uses_the_selected_list_and_range.
Print Assumptions every_mapped_object_is_a_dependency.
Print Assumptions no_extra_dependency.
End InspectSelectedDescriptor.

Inductive startup := Unfunded | Funded (remaining : nat).
Inductive startup_work := PoolDeletion | VolumeReclaim | NewWriter.

Definition restore_startup expected observed verified free debt :=
  if same_authority expected observed && verified && (debt <=? free)
  then Funded (free - debt) else Unfunded.

(* Charge a complete framed operation before issuing any of it. One queue
   cannot spend a separate copy of the residual budget. *)
Definition charge_startup s (_ : startup_work) cost : option startup :=
  match s with
  | Unfunded => None
  | Funded remaining =>
      if cost <=? remaining then Some (Funded (remaining - cost)) else None
  end.

Theorem no_startup_write_with_an_unverified_hold a b verified free debt work cost next :
  charge_startup (restore_startup a b verified free debt) work cost = Some next ->
  owner a = owner b /\ root_birth a = root_birth b /\ verified = true.
Proof.
  unfold restore_startup.
  destruct (same_authority a b && verified && (debt <=? free)) eqn:H;
    [|discriminate]. intros _. unfold same_authority in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[A B] V] _].
  now apply Nat.eqb_eq in A, B.
Qed.

Theorem startup_charges_share_one_budget a b verified free debt deletion reclaim write final :
  forall s1 s2,
    charge_startup (restore_startup a b verified free debt) PoolDeletion deletion = Some s1 ->
    charge_startup s1 VolumeReclaim reclaim = Some s2 ->
    charge_startup s2 NewWriter write = Some (Funded final) ->
    debt + deletion + reclaim + write + final = free.
Proof.
  unfold restore_startup.
  destruct (same_authority a b && verified && (debt <=? free)) eqn:H;
    [|discriminate]. apply andb_true_iff in H as [_ H]. apply Nat.leb_le in H.
  intros s1 s2. cbn. destruct (deletion <=? free - debt) eqn:D; [|discriminate].
  intros [= <-]. cbn. destruct (reclaim <=? free - debt - deletion) eqn:R;
    [|discriminate]. intros [= <-]. cbn.
  destruct (write <=? free - debt - deletion - reclaim) eqn:W; [|discriminate].
  intros [= <-]. apply Nat.leb_le in D, R, W. lia.
Qed.

Theorem funded_exact_fit_defers_both_cleanup_queues a b verified free :
  forall cost, 0 < cost ->
    charge_startup (restore_startup a b verified free free) PoolDeletion cost = None /\
    charge_startup (restore_startup a b verified free free) VolumeReclaim cost = None.
Proof.
  intros cost Positive. unfold restore_startup.
  destruct (same_authority a b && verified && (free <=? free)); [|now split].
  rewrite Nat.sub_diag. destruct cost; [lia|now split].
Qed.

Print Assumptions no_startup_write_with_an_unverified_hold.
Print Assumptions startup_charges_share_one_budget.
Print Assumptions funded_exact_fit_defers_both_cleanup_queues.

(* The closed owner has no allocator cursor. Its quote must nevertheless
   leave room for the first cold writer's generation refill. *)
Definition cold_startup_credit tail floor receipt refill :=
  tail - refill - floor - receipt.

Theorem cold_quote_keeps_the_refill_out_of_the_hold tail floor receipt refill debt :
  0 < debt -> debt <= cold_startup_credit tail floor receipt refill ->
  refill + floor + receipt + debt <= tail.
Proof. unfold cold_startup_credit. lia. Qed.

Theorem borrowing_the_refill_cannot_fund_a_hold tail floor receipt refill debt :
  0 < debt -> tail < refill + floor + receipt + debt ->
  cold_startup_credit tail floor receipt refill < debt.
Proof. unfold cold_startup_credit. lia. Qed.

Print Assumptions cold_quote_keeps_the_refill_out_of_the_hold.
Print Assumptions borrowing_the_refill_cannot_fund_a_hold.

(* First singleton carrier: a verified hold is not a serving capability.
   A pending handoff blocks the assigned operation only if its keys or
   ranges overlap. The caller must establish that disjointness. *)
Inductive protected_open := ProtectedClosed | ProtectedDraining (assignment : reentry) | ProtectedServing.

Definition begin_protected_drain registered assignment :=
  match registered, assignment with
  | Funded _, ResumeAssigned => ProtectedDraining ResumeAssigned
  | Funded _, RetirementOnly => ProtectedDraining RetirementOnly
  | _, _ => ProtectedClosed
  end.

Definition permits_startup_work state (_ : startup_work) :=
  match state with ProtectedServing => true | _ => false end.

Definition permits_assigned_work state funded pending overlap :=
  match state with
  | ProtectedDraining ResumeAssigned | ProtectedDraining RetirementOnly =>
      funded && negb (pending && overlap)
  | _ => false
  end.

Definition observe_protected_completion state (exact_completion : bool) :=
  match state with
  | ProtectedDraining ResumeAssigned =>
      if exact_completion then ProtectedDraining RetirementOnly else state
  | _ => state
  end.

Definition finish_protected_drain state exact_retirement custody_ended :=
  match state with
  | ProtectedDraining RetirementOnly =>
      if exact_retirement && custody_ended then ProtectedServing else state
  | _ => state
  end.

Theorem protected_drain_never_spends_on_unrelated_work registered assignment work :
  permits_startup_work (begin_protected_drain registered assignment) work = false.
Proof. destruct registered, assignment; reflexivity. Qed.

Theorem disjoint_pending_handoff_cannot_block_a_funded_assignment remaining :
  permits_assigned_work (begin_protected_drain (Funded remaining) ResumeAssigned)
    true true false = true /\
  permits_assigned_work (begin_protected_drain (Funded remaining) ResumeAssigned)
    true true true = false.
Proof. split; reflexivity. Qed.

Theorem selected_completion_only_changes_the_allowed_assignment :
  let completed := observe_protected_completion (ProtectedDraining ResumeAssigned) true in
  completed = ProtectedDraining RetirementOnly /\
  permits_startup_work completed NewWriter = false.
Proof. split; reflexivity. Qed.

Theorem leaving_protected_drain_requires_retirement_and_custody assignment exact ended :
  finish_protected_drain (ProtectedDraining assignment) exact ended = ProtectedServing ->
  assignment = RetirementOnly /\ exact = true /\ ended = true.
Proof. destruct assignment, exact, ended; simpl; try discriminate; auto. Qed.

Print Assumptions protected_drain_never_spends_on_unrelated_work.
Print Assumptions disjoint_pending_handoff_cannot_block_a_funded_assignment.
Print Assumptions selected_completion_only_changes_the_allowed_assignment.
Print Assumptions leaving_protected_drain_requires_retirement_and_custody.

(* The current singleton has two label witnesses. In this conservative
   reader model, any surviving legacy witness could authorize an old open.
   Actual import may reject some mixed states earlier. *)
Inductive label_witness := LegacyLabel | ProtectedLabel | TornLabel.

Definition old_writer_may_open primary backup :=
  match primary, backup with
  | LegacyLabel, _ | _, LegacyLabel => true
  | _, _ => false
  end.

Definition may_select_first_debt primary backup exact_readback :=
  match primary, backup with
  | ProtectedLabel, ProtectedLabel => exact_readback
  | _, _ => false
  end.

Definition lose_one keep_primary primary backup :=
  if keep_primary : bool then (primary, TornLabel) else (TornLabel, backup).

Theorem first_debt_refuses_old_writer_after_either_copy_loss p b verified keep :
  may_select_first_debt p b verified = true ->
  let '(primary, backup) := lose_one keep p b in
  old_writer_may_open primary backup = false.
Proof. destruct p, b, keep; simpl; try discriminate; reflexivity. Qed.

Theorem first_debt_requires_both_exactly_read_labels p b verified :
  may_select_first_debt p b verified = true ->
  p = ProtectedLabel /\ b = ProtectedLabel /\ verified = true.
Proof. destruct p, b; simpl; try discriminate; auto. Qed.

Example a_legacy_fallback_can_open_after_losing_the_marked_copy :
  let '(primary, backup) := lose_one true LegacyLabel ProtectedLabel in
  old_writer_may_open primary backup = true.
Proof. reflexivity. Qed.

Print Assumptions first_debt_refuses_old_writer_after_either_copy_loss.
Print Assumptions first_debt_requires_both_exactly_read_labels.

(* Persistent refusal bits come from the selected owner, not from the
   mutable state used to regenerate the administrative-offline bit. *)
Definition rewrite_label_witness persistent_guard :=
  if persistent_guard : bool then ProtectedLabel else LegacyLabel.

Theorem rewriting_either_guarded_copy_preserves_refusal guard first_copy keep :
  guard = true ->
  let new := rewrite_label_witness guard in
  let p := if first_copy : bool then new else ProtectedLabel in
  let b := if first_copy then ProtectedLabel else new in
  let '(primary, backup) := lose_one keep p b in
  old_writer_may_open primary backup = false.
Proof. intros ->. destruct first_copy, keep; reflexivity. Qed.

Print Assumptions rewriting_either_guarded_copy_preserves_refusal.

(* The surrounding label regions can also carry independent records. For
   the admitted singleton with no lifecycle extension, the encoded label,
   layout and one-member roster are the complete discovery authority. *)
Module SingletonLabelReadback.
Record region := Region { authority : list nat; unrelated : list nat }.

Definition matches_admitted (admitted : list nat) copy :=
  if list_eq_dec Nat.eq_dec (authority copy) admitted then true else false.

Definition both_exact admitted primary backup :=
  matches_admitted admitted primary && matches_admitted admitted backup.

Theorem both_copy_authorities_must_match admitted primary backup :
  both_exact admitted primary backup = true ->
  authority primary = admitted /\ authority backup = admitted.
Proof.
  unfold both_exact, matches_admitted.
  destruct (list_eq_dec Nat.eq_dec (authority primary) admitted),
           (list_eq_dec Nat.eq_dec (authority backup) admitted);
    simpl; intuition discriminate.
Qed.

Theorem other_region_bytes_do_not_select_a_label admitted primary backup a b :
  both_exact admitted (Region (authority primary) a) (Region (authority backup) b) =
  both_exact admitted primary backup.
Proof. reflexivity. Qed.

Print Assumptions both_copy_authorities_must_match.
Print Assumptions other_region_bytes_do_not_select_a_label.
End SingletonLabelReadback.

(* Classify a witness against the two expected encoded images, not merely
   its feature mask. Anything else, including a torn copy, is Unverified. *)
Module InstallGuard.
Inductive copy := ExactOld | ExactMarked | Unverified.
Inductive action := WriteBackup | WritePrimary | ReadBackPair | Refuse.

Definition next_action primary backup :=
  match primary, backup with
  | ExactOld, ExactOld => WriteBackup
  | ExactOld, ExactMarked => WritePrimary
  | ExactMarked, ExactMarked => ReadBackPair
  | _, _ => Refuse
  end.

Definition write_copy operation primary backup :=
  match operation with
  | WriteBackup => (primary, ExactMarked)
  | WritePrimary => (ExactMarked, backup)
  | _ => (primary, backup)
  end.

Theorem one_backup_write_is_not_a_settled_pair :
  let '(primary, backup) := write_copy (next_action ExactOld ExactOld) ExactOld ExactOld in
  next_action primary backup = WritePrimary.
Proof. reflexivity. Qed.

Theorem retry_never_rewrites_an_exact_marked_copy primary backup :
  (primary = ExactMarked -> next_action primary backup <> WritePrimary) /\
  (backup = ExactMarked -> next_action primary backup <> WriteBackup).
Proof. destruct primary, backup; simpl; intuition discriminate. Qed.

Theorem mate_without_exact_authority_is_not_repaired primary backup :
  primary = Unverified \/ backup = Unverified -> next_action primary backup = Refuse.
Proof. destruct primary, backup; simpl; intuition discriminate. Qed.

Theorem readback_requires_both_marked_images primary backup :
  next_action primary backup = ReadBackPair -> primary = ExactMarked /\ backup = ExactMarked.
Proof. destruct primary, backup; simpl; intuition discriminate. Qed.

Print Assumptions one_backup_write_is_not_a_settled_pair.
Print Assumptions retry_never_rewrites_an_exact_marked_copy.
Print Assumptions mate_without_exact_authority_is_not_repaired.
Print Assumptions readback_requires_both_marked_images.
End InstallGuard.

Module GuardCustody.
(* Member admission includes effective write exclusion and the identity
   check on the claimed handle. An import record alone is not admission. *)
Inductive owner := Unclaimed | ImportHeld | MemberHeld | LabelIoInFlight.
Inductive event := TakeImport | TakeMember (verified : bool) | IssueLabelIo
  | JoinLabelIo | ReleaseMember | ReleaseImport.

Definition step state operation : option owner :=
  match state, operation with
  | Unclaimed, TakeImport => Some ImportHeld
  | ImportHeld, TakeMember true => Some MemberHeld
  | MemberHeld, IssueLabelIo => Some LabelIoInFlight
  | LabelIoInFlight, JoinLabelIo => Some MemberHeld
  | MemberHeld, ReleaseMember => Some ImportHeld
  | ImportHeld, ReleaseImport => Some Unclaimed
  | _, _ => None
  end.

Theorem label_io_requires_both_claims state next :
  step state IssueLabelIo = Some next -> state = MemberHeld /\ next = LabelIoInFlight.
Proof. destruct state; simpl; try discriminate; intros [= <-]; auto. Qed.

Theorem import_release_requires_member_release state next :
  step state ReleaseImport = Some next -> state = ImportHeld /\ next = Unclaimed.
Proof. destruct state; simpl; try discriminate; intros [= <-]; auto. Qed.

Theorem no_claim_release_while_label_io_is_in_flight :
  step LabelIoInFlight ReleaseMember = None /\ step LabelIoInFlight ReleaseImport = None.
Proof. split; reflexivity. Qed.

(* This observation uses a retained read-only handle, not TakeMember.
   It cannot supply the writer claim used by IssueLabelIo. *)
Definition admit_closed_inspection state retained_read_only exported_singleton :=
  match state with
  | ImportHeld => retained_read_only && exported_singleton
  | _ => false
  end.

Theorem closed_inspection_requires_local_custody_without_label_io state retained exported :
  admit_closed_inspection state retained exported = true ->
  state = ImportHeld /\ retained = true /\ exported = true /\ step state IssueLabelIo = None.
Proof. destruct state; simpl; try discriminate. rewrite andb_true_iff. intuition. Qed.

(* An intact exported label pair can coexist with an unfinished destroy.
   Only a clear witness on the same member permits replay for inspection. *)
Inductive destroy_evidence := Clear | PendingOrUnreadable.

Definition may_replay_for_inspection state retained exported evidence :=
  match evidence with
  | Clear => admit_closed_inspection state retained exported
  | PendingOrUnreadable => false
  end.

Theorem unfinished_destroy_refuses_inspection_replay state retained exported :
  may_replay_for_inspection state retained exported PendingOrUnreadable = false.
Proof. reflexivity. Qed.

Print Assumptions label_io_requires_both_claims.
Print Assumptions import_release_requires_member_release.
Print Assumptions no_claim_release_while_label_io_is_in_flight.
Print Assumptions closed_inspection_requires_local_custody_without_label_io.
Print Assumptions unfinished_destroy_refuses_inspection_replay.
End GuardCustody.

(* Exact identities stand for authenticated references, not generations
   taken alone. The protected projection binds the dataset root, coverage,
   roster and policy that an unrelated edit must leave unchanged. *)
Record stream_hold := StreamHold {
  descriptor_birth : nat;
  protected_projection : nat;
  held_bytes : nat
}.

Inductive selected_stream :=
| NoHold
| Reserved (hold : stream_hold)
| Assigned (hold : stream_hold) (predecessor : nat)
| AwaitingRetirement (hold : stream_hold) (completion : nat).

Definition carry_unrelated stream unchanged : option selected_stream :=
  match stream with
  | NoHold => Some NoHold
  | Assigned _ _ => None
  | Reserved _ | AwaitingRetirement _ _ =>
      if unchanged : bool then Some stream else None
  end.

Definition release_hold stream observed_completion retired custody_ended :=
  match stream with
  | AwaitingRetirement _ completion =>
      if (completion =? observed_completion) && retired && custody_ended
      then NoHold else stream
  | _ => stream
  end.

Theorem unrelated_edits_preserve_exact_descriptor stream :
  forall edits next,
    fold_left (fun current unchanged =>
      match current with
      | Some state => carry_unrelated state unchanged
      | None => None
      end) edits (Some stream) = Some next ->
    next = stream.
Proof.
  induction edits as [|unchanged rest IH]; intros next H.
  - now injection H.
  - simpl in H. destruct stream; destruct unchanged; simpl in H;
      try solve [apply IH; exact H];
      assert (Closed : forall xs : list bool,
        fold_left (fun current unchanged =>
          match current with
          | Some state => carry_unrelated state unchanged
          | None => None
          end) xs None = None)
      by (induction xs; simpl; auto);
      rewrite Closed in H; discriminate.
Qed.

Theorem unrelated_edit_cannot_replace_the_assigned_predecessor hold predecessor unchanged :
  carry_unrelated (Assigned hold predecessor) unchanged = None.
Proof. reflexivity. Qed.

Theorem releasing_a_selected_hold_requires_exact_retirement stream observed retired ended :
  stream <> NoHold -> release_hold stream observed retired ended = NoHold ->
  exists hold, stream = AwaitingRetirement hold observed /\ retired = true /\ ended = true.
Proof.
  destruct stream as [|hold|hold predecessor|hold completion]; simpl; try congruence.
  destruct ((completion =? observed) && retired && ended) eqn:H; [|discriminate].
  intros _ _. repeat rewrite andb_true_iff in H.
  destruct H as [[Exact Retired] Ended]. apply Nat.eqb_eq in Exact. subst. eauto.
Qed.

Print Assumptions unrelated_edits_preserve_exact_descriptor.
Print Assumptions unrelated_edit_cannot_replace_the_assigned_predecessor.
Print Assumptions releasing_a_selected_hold_requires_exact_retirement.

(* On a direct singleton the class is not part of the physical slot name.
   A committed handoff may outlive both tombstones. *)
Inductive slot_class := DataSlot | MetadataSlot.

Definition no_raw_retirement key payload_live receipt_live
    (pending : list (slot_class * nat)) :=
  negb (payload_live || receipt_live ||
        existsb (fun entry => Nat.eqb key (snd entry)) pending).

Theorem empty_slots_cannot_discharge_a_handoff key class pending :
  In (class, key) pending -> no_raw_retirement key false false pending = false.
Proof.
  intro H. simpl. unfold no_raw_retirement. simpl.
  assert (existsb (fun entry : slot_class * nat => key =? snd entry) pending = true)
    as Found.
  { apply existsb_exists. exists (class, key). now rewrite Nat.eqb_refl. }
  now rewrite Found.
Qed.

Theorem an_unrelated_handoff_does_not_block_empty_slots key pending :
  (forall class, ~ In (class, key) pending) ->
  no_raw_retirement key false false pending = true.
Proof.
  intro H. unfold no_raw_retirement. simpl.
  destruct (existsb _ pending) eqn:Found; [|reflexivity].
  apply existsb_exists in Found as [[class subject] [Present Equal]].
  simpl in Equal. apply Nat.eqb_eq in Equal. subst.
  now exfalso; apply (H class).
Qed.

Print Assumptions empty_slots_cannot_discharge_a_handoff.
Print Assumptions an_unrelated_handoff_does_not_block_empty_slots.

Module WholeStreamRetirement.

(* The birth identifies Pool, dataset and stream incarnation. The head
   token identifies the exact authenticated head, not its sequence alone. *)
Record head := Head { birth : nat; token : nat; first : nat; last : nat }.

Definition same_head a b :=
  (birth a =? birth b) && (token a =? token b) &&
  (first a =? first b) && (last a =? last b).

Definition release_finishing expected closed completion_exact settled ended :=
  same_head expected closed && completion_exact && settled && ended.

(* Charges have fixed roles, not just a total width. *)
Record retained_charge := Charge {
  held_range : nat * nat;
  landing_range : nat * nat;
  inventory_range : nat * nat
}.

Definition same_range (a b : nat * nat) :=
  (fst a =? fst b) && (snd a =? snd b).

Lemma same_range_exact a b : same_range a b = true -> a = b.
Proof.
  destruct a, b. unfold same_range; simpl.
  rewrite andb_true_iff, !Nat.eqb_eq. intros [-> ->]. reflexivity.
Qed.

Definition prepared_matches expected closed charged observed :=
  same_head expected closed &&
  same_range (held_range charged) (held_range observed) &&
  same_range (landing_range charged) (landing_range observed) &&
  same_range (inventory_range charged) (inventory_range observed).

Theorem prepared_matches_the_exact_head_and_charged_ranges expected closed charged observed :
  prepared_matches expected closed charged observed = true ->
  expected = closed /\ charged = observed.
Proof.
  destruct expected, closed, charged, observed. unfold prepared_matches, same_head; cbn.
  rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[[[[B T] F] L] H] S] I]. apply same_range_exact in H, S, I.
  now subst.
Qed.

Print Assumptions prepared_matches_the_exact_head_and_charged_ranges.

Theorem release_requires_exact_closed_head expected closed exact settled ended :
  release_finishing expected closed exact settled ended = true ->
  expected = closed /\ exact = true /\ settled = true /\ ended = true.
Proof.
  destruct expected as [b t f l], closed as [b' t' f' l']; simpl.
  unfold release_finishing, same_head; cbn.
  rewrite !andb_true_iff.
  intros ((((((B & T) & F) & L) & E) & S) & C).
  apply Nat.eqb_eq in B, T, F, L. subst. auto.
Qed.

(* Physical reuse needs its own selected inventory and retention proof.
   A missing pin from this owner alone does not prove all views released. *)
Definition may_reuse finishing_released (retained : list bool) reclaim_selected :=
  finishing_released && negb (existsb (fun pinned => pinned) retained) && reclaim_selected.

Theorem a_retained_view_blocks_reuse closed retained selected :
  In true retained -> may_reuse closed retained selected = false.
Proof.
  intro H. assert (existsb (fun pinned => pinned) retained = true) as P.
  { apply existsb_exists. now exists true. }
  unfold may_reuse. now rewrite P; simpl; repeat rewrite andb_false_r.
Qed.

Theorem logical_close_is_not_a_reclaim_decision retained :
  may_reuse true retained false = false.
Proof. unfold may_reuse. now rewrite andb_false_r. Qed.

Theorem outstanding_custody_blocks_reuse expected closed exact settled retained selected :
  may_reuse (release_finishing expected closed exact settled false) retained selected = false.
Proof. unfold may_reuse, release_finishing. now rewrite andb_false_r. Qed.

(* Residual credit is projected anew from the selected state. [gross]
   includes the two disjoint charges (retained bytes, unused reservation).
   Neither reconstruction nor logical close subtracts bytes from retained. *)
Definition available (gross retained finishing : nat) (closed : bool) :=
  gross - retained - (if closed then 0 else finishing).

Theorem close_releases_only_unused_credit gross retained finishing :
  retained + finishing <= gross ->
  available gross retained finishing true =
    available gross retained finishing false + finishing.
Proof. unfold available. lia. Qed.

Theorem retained_bytes_do_not_become_credit_on_close gross retained finishing :
  retained <= gross -> available gross retained finishing true + retained = gross.
Proof. unfold available. lia. Qed.

Print Assumptions release_requires_exact_closed_head.
Print Assumptions a_retained_view_blocks_reuse.
Print Assumptions logical_close_is_not_a_reclaim_decision.
Print Assumptions outstanding_custody_blocks_reuse.
Print Assumptions close_releases_only_unused_credit.
Print Assumptions retained_bytes_do_not_become_credit_on_close.
End WholeStreamRetirement.
