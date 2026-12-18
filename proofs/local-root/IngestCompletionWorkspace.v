(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One existing Pool-selected assignment. Addresses stand for physical
   bytes, and Expected includes the exact framing and assigned births. *)
Record Assignment := {
  start : nat;
  width : nat;
  Expected : nat -> nat
}.

Definition inside a i := (start a <=? i) && (i <? start a + width a).

(* A staging planner can choose bytes after the old stop header even
   while they lie inside the full ordinary append window. *)
Definition disjoint_append_window a low high :=
  (start a + width a <=? low) || (high <=? start a).

Theorem disjoint_append_window_cannot_spend_workspace a low high i :
  disjoint_append_window a low high = true -> low <= i < high -> inside a i = false.
Proof.
  unfold disjoint_append_window, inside. intros Separate I.
  apply orb_true_iff in Separate as [Before | After].
  - apply Nat.leb_le in Before.
    assert ((i <? start a + width a) = false) as Outside by (apply Nat.ltb_ge; lia).
    now rewrite Outside, andb_false_r.
  - apply Nat.leb_le in After.
    assert ((start a <=? i) = false) as Outside by (apply Nat.leb_gt; lia).
    now rewrite Outside.
Qed.

Example after_stop_can_still_be_in_the_append_window :
  let a := {| start := 8; width := 2; Expected := fun _ => 0 |} in
  7 <= start a /\ disjoint_append_window a 4 16 = false /\ inside a 8 = true.
Proof. cbn. split; [lia | now split]. Qed.

Print Assumptions disjoint_append_window_cannot_spend_workspace.

Definition Media := nat -> nat.
Definition write a (previous observed : Media) : Media :=
  fun i => if inside a i then observed i else previous i.

Inductive Choice := Predecessor | Unsettled | Completion.

(* Without a separately verified reachability transition, a split
   supplies no authority. OrderedPublication below models that transition
   without treating a mixed observation as permission to rewrite. *)
Inductive Observation := Old | New | Unknown.
Definition resolve_pair root inventory :=
  match root, inventory with
  | Old, Old => Predecessor
  | New, New => Completion
  | _, _ => Unsettled
  end.

Theorem split_observations_do_not_choose_a_root :
  resolve_pair Old New = Unsettled /\ resolve_pair New Old = Unsettled.
Proof. split; reflexivity. Qed.

Record State := {
  choice : Choice;
  bytes : Media;
  append_cursor : nat;
  receipt_ceiling : nat
}.

(* The observations are supplied by the existing Pool owner, not inferred
   from the bytes in the workspace. Exclusion covers every recoverable
   predecessor, including repair/fallback, and ordinary allocator views. *)
Record Authority := {
  exact_assignment : bool;
  custody_ended : bool;
  excluded : bool
}.

Definition may_rewrite auth s :=
  match choice s with
  | Predecessor => exact_assignment auth && custody_ended auth && excluded auth
  | _ => false
  end.

(* A crash during a retry may leave arbitrary contents in the assigned
   range. No write outside that range or advance of another allocator is
   admitted by this transition. *)
Definition retry a auth s observed :=
  if may_rewrite auth s then
    {| choice := choice s; bytes := write a (bytes s) observed;
       append_cursor := append_cursor s; receipt_ceiling := receipt_ceiling s |}
  else s.

Fixpoint retries a s (attempts : list (Authority * Media)) :=
  match attempts with
  | [] => s
  | (auth, image) :: rest => retries a (retry a auth s image) rest
  end.

Theorem any_number_of_tears_preserves_ordinary_state a s attempts :
  let final := retries a s attempts in
  choice final = choice s /\
  append_cursor final = append_cursor s /\
  receipt_ceiling final = receipt_ceiling s /\
  forall i, inside a i = false -> bytes final i = bytes s i.
Proof.
  revert s. induction attempts as [|[auth image] rest IH]; intro s; cbn [retries].
  - repeat split; reflexivity.
  - specialize (IH (retry a auth s image)). unfold retry in *.
    destruct (may_rewrite auth s); [|exact IH].
    destruct IH as (ChoiceSame & CursorSame & CeilingSame & Outside).
    repeat split; try assumption. intros i H.
    rewrite (Outside i H). cbn [bytes]. unfold write. now rewrite H.
Qed.

Theorem disputed_authority_and_completed_choices_cannot_rewrite a auth s observed :
  choice s <> Predecessor \/ exact_assignment auth = false \/
  custody_ended auth = false \/ excluded auth = false -> retry a auth s observed = s.
Proof.
  intros H. unfold retry, may_rewrite. destruct (choice s); try reflexivity.
  destruct H as [H | [H | [H | H]]]; try congruence;
    rewrite H; repeat rewrite andb_false_r; reflexivity.
Qed.

Definition matches a media :=
  forallb (fun i => media i =? Expected a i) (seq (start a) (width a)).

(* [sealed] requires a successful member barrier under this exact attempt
   before fresh readback; it is not inferred from a plausible header. *)
Definition may_select a auth s (sealed : bool) :=
  may_rewrite auth s && sealed && (0 <? width a) && matches a (bytes s).

Theorem selection_requires_exact_sealed_workspace a auth s sealed :
  may_select a auth s sealed = true ->
  may_rewrite auth s = true /\ sealed = true /\ 0 < width a /\
  forall i, inside a i = true -> bytes s i = Expected a i.
Proof.
  unfold may_select, matches. rewrite !andb_true_iff.
  intros (((Rewrite & Sealed) & Nonempty) & Match).
  apply Nat.ltb_lt in Nonempty. repeat split; try assumption.
  intros i InRange. unfold inside in InRange.
  apply andb_true_iff in InRange as [Low High].
  apply Nat.leb_le in Low. apply Nat.ltb_lt in High.
  apply forallb_forall with (x := i) in Match.
  - now apply Nat.eqb_eq in Match.
  - apply in_seq. lia.
Qed.

Theorem after_any_tears_one_exact_rewrite_can_be_verified a auth s attempts :
  0 < width a -> may_rewrite auth s = true ->
  may_select a auth (retry a auth (retries a s attempts) (Expected a)) true = true.
Proof.
  intros Nonempty Allowed.
  destruct (any_number_of_tears_preserves_ordinary_state a s attempts) as [ChoiceSame _].
  assert (May : may_rewrite auth (retries a s attempts) = true).
  { unfold may_rewrite in *. now rewrite ChoiceSame. }
  assert (MayFinal : may_rewrite auth (retry a auth (retries a s attempts) (Expected a)) = true).
  { unfold retry. rewrite May. exact May. }
  apply Nat.ltb_lt in Nonempty. unfold may_select. rewrite MayFinal, Nonempty.
  cbn. unfold retry. rewrite May. cbn [bytes].
  unfold matches. apply forallb_forall. intros i I.
  apply in_seq in I as [Low High]. unfold write, inside.
  apply Nat.leb_le in Low. apply Nat.ltb_lt in High.
  now rewrite Low, High, Nat.eqb_refl.
Qed.

Print Assumptions any_number_of_tears_preserves_ordinary_state.
Print Assumptions split_observations_do_not_choose_a_root.
Print Assumptions disputed_authority_and_completed_choices_cannot_rewrite.
Print Assumptions selection_requires_exact_sealed_workspace.
Print Assumptions after_any_tears_one_exact_rewrite_can_be_verified.

Module OrderedPublication.

(* Installing an inventory can make a prepare reachable before the receipt
   selector chooses it. Do not equate every old-receipt observation with
   permission to rewrite. [OldOnly] and [NewOnly] exclude an unresolved
   alternative view. A repair can reach them only after verification. *)
Inductive span_view := OldOnly | NewOnly | SpanUnsettled.
Inductive action := Refuse | Rewrite | Select | Retire.

Definition recover span receipt (predecessor_exact completion_exact rewrite_safe : bool) :=
  match span, receipt with
  | OldOnly, Old => if predecessor_exact && rewrite_safe then Rewrite else Refuse
  | NewOnly, Old => if predecessor_exact && completion_exact then Select else Refuse
  | NewOnly, New => if completion_exact then Retire else Refuse
  | _, _ => Refuse
  end.

Theorem no_new_receipt_on_predecessor_inventory p c w :
  recover OldOnly New p c w = Refuse.
Proof. reflexivity. Qed.

Theorem reachable_workspace_is_not_rewritten span receipt p c w :
  span <> OldOnly -> recover span receipt p c w <> Rewrite.
Proof. destruct span, receipt, p, c, w; simpl; congruence. Qed.

Theorem selecting_from_installed_inventory_requires_both_closures span receipt p c w :
  recover span receipt p c w = Select ->
  span = NewOnly /\ receipt = Old /\ p = true /\ c = true.
Proof. destruct span, receipt, p, c, w; simpl; intuition discriminate. Qed.

Theorem exact_selected_completion_can_only_retire span p c w :
  recover span New p c w <> Rewrite /\ recover span New p c w <> Select.
Proof. destruct span, p, c; simpl; split; discriminate. Qed.

(* One can issue the witness only after I1 has survived the final readback
   of both span copies, apart from the retained-closure checks above. This
   models the ordered publication, not which copy a device loses. *)
Definition may_write_receipt_witness left_i1 right_i1 p c :=
  left_i1 && right_i1 && p && c.

Theorem witness_needs_both_span_copies_and_closures left_i1 right_i1 p c :
  may_write_receipt_witness left_i1 right_i1 p c = true ->
  left_i1 = true /\ right_i1 = true /\ p = true /\ c = true.
Proof. unfold may_write_receipt_witness. now rewrite !andb_true_iff; tauto. Qed.

(* Given only erasure of one copy (not restoration of stale bytes), the
   surviving copy still reaches I1 after granting the witness. *)
Theorem witness_survives_either_span_copy_loss l r p c (lose_left : bool) :
  may_write_receipt_witness l r p c = true ->
  (if lose_left then r else l) = true.
Proof.
  intro H. apply witness_needs_both_span_copies_and_closures in H as [L [R _]].
  now destruct lose_left.
Qed.

Print Assumptions no_new_receipt_on_predecessor_inventory.
Print Assumptions reachable_workspace_is_not_rewritten.
Print Assumptions selecting_from_installed_inventory_requires_both_closures.
Print Assumptions exact_selected_completion_can_only_retire.
Print Assumptions witness_needs_both_span_copies_and_closures.
Print Assumptions witness_survives_either_span_copy_loss.
End OrderedPublication.

Module LandingRange.

(* The exclusion keeps its exact address through I1/R0 and I1/R1.
   Layout is ordered: hold, root slot, receipt slot, I1, I0. Widths
   include framing for the records and alignment for each reservation.
   The caller has already checked that the enclosing gap is legal. *)
Definition fits capacity hold root_slot receipt_slot successor predecessor :=
  hold + root_slot + receipt_slot + successor + predecessor <=? capacity.

Theorem funded_landing_leaves_hold_untouched capacity hold root_slot receipt_slot successor predecessor
    base offset :
  fits capacity hold root_slot receipt_slot successor predecessor = true ->
  base + hold <= offset < base + hold + root_slot + receipt_slot ->
  offset < base + capacity /\ ~ (base <= offset < base + hold).
Proof. unfold fits. intros Paid Landing. apply Nat.leb_le in Paid. lia. Qed.

Theorem funded_landing_ends_before_both_inventories hold root_slot receipt_slot successor predecessor
    base offset :
  base + hold <= offset < base + hold + root_slot + receipt_slot ->
  ~ (base + hold + root_slot + receipt_slot <= offset <
     base + hold + root_slot + receipt_slot + successor + predecessor).
Proof. lia. Qed.

Print Assumptions funded_landing_leaves_hold_untouched.
Print Assumptions funded_landing_ends_before_both_inventories.
End LandingRange.

Module InstalledPrepare.

(* The upstream check supplies the expected identity from the frozen
   assignment and the authenticated selected predecessor. The observed
   frame identity includes address, birth and full framed-byte identity.
   A list here enumerates every retained row intersecting either slot. *)
Inductive landing_status := Unused | Installed | Conflict.

Definition inspect (expected_root expected_receipt : nat) (settled : bool) (rows : list nat) :=
  if settled then
    match rows with
    | nil => Unused
    | root :: receipt :: nil =>
        if (root =? expected_root) && (receipt =? expected_receipt)
        then Installed else Conflict
    | _ => Conflict
    end
  else Conflict.

Theorem installed_needs_exactly_the_assigned_pair root receipt settled rows :
  inspect root receipt settled rows = Installed ->
  settled = true /\ rows = root :: receipt :: nil.
Proof.
  unfold inspect. destruct settled, rows as [|r [|s [|extra rest]]]; try discriminate.
  destruct (_ && _) eqn:Checked; try discriminate. intros _.
  apply andb_true_iff in Checked as [Root Receipt].
  apply Nat.eqb_eq in Root, Receipt. now subst.
Qed.

Theorem only_a_settled_empty_landing_is_unused root receipt settled rows :
  inspect root receipt settled rows = Unused <-> settled = true /\ rows = nil.
Proof.
  unfold inspect. destruct settled; [| intuition discriminate].
  destruct rows as [|r [|s rest]]; try (intuition discriminate).
  destruct rest as [|extra rest]; [| intuition discriminate].
  destruct ((r =? root) && (s =? receipt)); intuition discriminate.
Qed.

Definition inspect_predecessor expected observed settled rows :=
  match inspect 0 0 ((expected =? observed) && settled) rows with
  | Unused => Unused
  | _ => Conflict
  end.

Theorem unused_binds_the_exact_inventory expected observed settled rows :
  inspect_predecessor expected observed settled rows = Unused ->
  expected = observed /\ settled = true /\ rows = nil.
Proof.
  unfold inspect_predecessor. destruct (inspect 0 0 _ rows) eqn:Checked; try discriminate.
  intros _. apply only_a_settled_empty_landing_is_unused in Checked as [Matched Empty].
  apply andb_true_iff in Matched as [Same Settled].
  apply Nat.eqb_eq in Same. auto.
Qed.

Definition retry_before_receipt span predecessor_exact landing :=
  OrderedPublication.recover span Old predecessor_exact
    (match landing with Installed => true | _ => false end)
    (match landing with Unused => true | _ => false end).

(* An authenticated parent can explain a refusal without proving a completion. *)
Inductive predecessor_observation := Assigned | LinkedButUnverified | Unrelated.

Definition observe_predecessor assigned current previous settled :=
  if assigned =? current then Assigned
  else if (assigned =? previous) && settled then LinkedButUnverified
  else Unrelated.

Theorem linked_observation_requires_the_exact_settled_parent assigned current parent settled :
  observe_predecessor assigned current parent settled = LinkedButUnverified ->
  assigned <> current /\ assigned = parent /\ settled = true.
Proof.
  unfold observe_predecessor. destruct (assigned =? current) eqn:Here; try discriminate.
  destruct (_ && _) eqn:Parent; try discriminate. intros _.
  apply andb_true_iff in Parent as [Parent Settled].
  apply Nat.eqb_neq in Here. apply Nat.eqb_eq in Parent. auto.
Qed.

Theorem conflict_never_rewrites_or_selects span predecessor_exact :
  retry_before_receipt span predecessor_exact Conflict = OrderedPublication.Refuse.
Proof. destruct span, predecessor_exact; reflexivity. Qed.

Theorem installed_never_rewrites span predecessor_exact :
  retry_before_receipt span predecessor_exact Installed <> OrderedPublication.Rewrite.
Proof. destruct span, predecessor_exact; discriminate. Qed.

Theorem only_the_successor_with_both_closures_can_select span predecessor_exact landing :
  retry_before_receipt span predecessor_exact landing = OrderedPublication.Select <->
  span = OrderedPublication.NewOnly /\ predecessor_exact = true /\ landing = Installed.
Proof. destruct span, predecessor_exact, landing; simpl; intuition discriminate. Qed.

Definition verify_installed parent geometry selected settled root receipt rows :=
  inspect root receipt (parent && geometry && selected && settled) rows.

(* The candidate is evidence for a later custody-bound attempt. It is not
   the composition returned by closed startup, even after verification. *)
Definition closed_composition (predecessor : nat) (landing : landing_status) (verified : bool) : option nat :=
  if verified then
    match landing with Unused | Installed => Some predecessor | Conflict => None end
  else None.

Theorem closed_composition_never_exposes_unselected_root predecessor landing verified observed :
  closed_composition predecessor landing verified = Some observed ->
  observed = predecessor /\ verified = true /\ landing <> Conflict.
Proof. destruct landing, verified; simpl; intros Equal; inversion Equal; intuition discriminate. Qed.

(* Freeze the receipt's non-payload fields, including its replay seal.
   Both digests are computed from the independently derived composition. *)
Definition derive_receipt (plan root : nat) (digest : nat -> nat) :=
  (plan, digest root, digest root).

Theorem receipt_derivation_preserves_plan_and_binds_root plan root digest frozen body target :
  derive_receipt plan root digest = (frozen, body, target) ->
  frozen = plan /\ body = digest root /\ target = digest root.
Proof. unfold derive_receipt. intros [= <- <- <-]. auto. Qed.

Theorem verification_requires_assignment_and_exact_pair parent geometry selected settled root receipt rows :
  verify_installed parent geometry selected settled root receipt rows = Installed ->
  parent = true /\ geometry = true /\ selected = true /\ settled = true /\
  rows = root :: receipt :: nil.
Proof.
  unfold verify_installed. intros Verified.
  apply installed_needs_exactly_the_assigned_pair in Verified as [Checks Rows].
  rewrite !andb_true_iff in Checks. tauto.
Qed.

Print Assumptions installed_needs_exactly_the_assigned_pair.
Print Assumptions only_a_settled_empty_landing_is_unused.
Print Assumptions unused_binds_the_exact_inventory.
Print Assumptions conflict_never_rewrites_or_selects.
Print Assumptions installed_never_rewrites.
Print Assumptions only_the_successor_with_both_closures_can_select.
Print Assumptions verification_requires_assignment_and_exact_pair.
Print Assumptions closed_composition_never_exposes_unselected_root.
Print Assumptions receipt_derivation_preserves_plan_and_binds_root.
Print Assumptions linked_observation_requires_the_exact_settled_parent.
End InstalledPrepare.

Module SignedCoverage.
Import InstalledPrepare.

(* One direct-reuse chunk, already checked by the filesystem and Pool.
   Birth abstracts the full member-scoped payload and receipt identity.
   Offset and length are logical, not framed. The upstream graph check
   supplies the inode identity and asserts that no unrelated state changed. *)
Record chunk := Chunk { offset : nat; length : nat; birth : nat }.

Definition same_chunk a b :=
  (offset a =? offset b) && (length a =? length b) && (birth a =? birth b).

Fixpoint same_mapping frozen signed :=
  match frozen, signed with
  | [], [] => true
  | a :: rest, b :: remaining => same_chunk a b && same_mapping rest remaining
  | _, _ => false
  end.

Lemma same_mapping_exact frozen signed : same_mapping frozen signed = true -> frozen = signed.
Proof.
  revert signed. induction frozen as [|[a n k] rest IH];
    destruct signed as [|[b m j] remaining]; simpl; try discriminate; auto.
  unfold same_chunk. simpl. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[-> ->] ->] Match]. now rewrite (IH remaining Match).
Qed.

Definition checked landing graphs unchanged funded expected_inode signed_inode frozen signed :=
  match landing with
  | Installed => graphs && unchanged && funded && (expected_inode =? signed_inode) && same_mapping frozen signed
  | _ => false
  end.

Theorem checked_requires_signed_exact_ordered_coverage
    landing graphs unchanged funded expected_inode signed_inode frozen signed :
  checked landing graphs unchanged funded expected_inode signed_inode frozen signed = true ->
  landing = Installed /\ graphs = true /\ unchanged = true /\ funded = true /\
  expected_inode = signed_inode /\ frozen = signed.
Proof.
  destruct landing; simpl; try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. intros [[[[G U] F] I] M].
  apply same_mapping_exact in M. repeat split; assumption || reflexivity.
Qed.

Example signed_equal_length_substitution_refuses :
  checked Installed true true true 1 1 [Chunk 0 4 2] [Chunk 0 4 3] = false.
Proof. reflexivity. Qed.

Example matching_chunks_do_not_authorize_unrelated_changes :
  checked Installed true false true 1 1 [Chunk 0 4 2] [Chunk 0 4 2] = false.
Proof. reflexivity. Qed.

Definition closed_coverage quiet inode_edit unrelated accounting landing graphs funded
    expected_inode signed_inode frozen signed :=
  quiet && checked landing graphs (inode_edit && unrelated && accounting) funded
    expected_inode signed_inode frozen signed.

Theorem closed_coverage_requires_quiescence_and_unchanged_state
    quiet inode_edit unrelated accounting landing graphs funded expected_inode signed_inode frozen signed :
  closed_coverage quiet inode_edit unrelated accounting landing graphs funded
    expected_inode signed_inode frozen signed = true ->
  quiet = true /\ inode_edit = true /\ unrelated = true /\ accounting = true /\ frozen = signed.
Proof.
  unfold closed_coverage. rewrite andb_true_iff. intros [Q Accepted].
  apply checked_requires_signed_exact_ordered_coverage in Accepted.
  destruct Accepted as [_ [_ [U [_ [_ Rows]]]]].
  rewrite !andb_true_iff in U. destruct U as [[I N] A]. auto.
Qed.

(* This inspection returns a graph verdict only, not a coverage or
   selection decision. The raw boundary admits only an installed pair. *)
Definition inspect_graphs landing (predecessor_ok successor_ok : bool) : option bool :=
  match landing with
  | Installed => Some (predecessor_ok && successor_ok)
  | _ => None
  end.

Theorem successful_inspection_requires_both_graphs landing predecessor_ok successor_ok :
  inspect_graphs landing predecessor_ok successor_ok = Some true ->
  landing = Installed /\ predecessor_ok = true /\ successor_ok = true.
Proof. destruct landing, predecessor_ok, successor_ok; simpl; intuition discriminate. Qed.

Print Assumptions checked_requires_signed_exact_ordered_coverage.
Print Assumptions closed_coverage_requires_quiescence_and_unchanged_state.
Print Assumptions successful_inspection_requires_both_graphs.
(* The evidence preimage names the exact authenticated assignment, both
   signed roots, the stream target and the ordered exact receipt operands.
   Identities abstract the full fixed-width wire fields. Equality of hashes
   is not axiomatized as injective: the caller assumes collision resistance
   and a canonical, unambiguous encoding of this preimage. *)
Record coverage_preimage := CoveragePreimage {
  predecessor_choice : nat;
  signed_base : nat;
  signed_successor : nat;
  terminal : nat;
  stream_target : nat;
  ordered_receipts : list chunk
}.

Definition coverage_evidence quiet inode_edit unrelated accounting landing graphs funded
    expected_inode signed_inode signed (assignment : coverage_preimage) :=
  if closed_coverage quiet inode_edit unrelated accounting landing graphs funded
       expected_inode signed_inode (ordered_receipts assignment) signed
  then Some assignment else None.

Theorem coverage_evidence_keeps_the_exact_verified_preimage
    quiet edit unrelated accounting landing graphs funded expected_inode signed_inode signed
    assignment evidence :
  coverage_evidence quiet edit unrelated accounting landing graphs funded
    expected_inode signed_inode signed assignment = Some evidence ->
  evidence = assignment /\ ordered_receipts evidence = signed /\
  quiet = true /\ edit = true /\ unrelated = true /\ accounting = true.
Proof.
  unfold coverage_evidence.
  destruct (closed_coverage quiet edit unrelated accounting landing graphs funded
    expected_inode signed_inode (ordered_receipts assignment) signed) eqn:Checked;
    try discriminate.
  intros Accepted. inversion Accepted; subst evidence.
  apply closed_coverage_requires_quiescence_and_unchanged_state in Checked.
  intuition.
Qed.

End SignedCoverage.

Module PreWitness.
(* Identities abstract exact authenticated values, not just sequence
   numbers. The selected predecessor receipt binds the assignment and
   frozen head. Inventory and the installed receipt are separate checks. *)
Record binding := Bind {
  member : nat;
  predecessor_receipt : nat;
  inventory : nat;
  installed_receipt : nat
}.

Definition same_binding expected current :=
  (member expected =? member current) &&
  (predecessor_receipt expected =? predecessor_receipt current) &&
  (inventory expected =? inventory current) &&
  (installed_receipt expected =? installed_receipt current).

Lemma same_binding_exact expected current :
  same_binding expected current = true -> expected = current.
Proof.
  destruct expected, current. unfold same_binding; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[[-> ->] ->] ->]. reflexivity.
Qed.

(* Only the current retained owner can create this observation. Ending
   either claim destroys it. No durable tickets or diagnostic booleans. *)
Inductive owner := NoCustody | LocalImportOnly | RetainedWriter (epoch : nat).
Record checked_under_custody := Checked {
  checked_epoch : nat;
  checked_binding : binding;
  exact_coverage : bool
}.

Record funding := Fund {
  write_requests : nat;
  write_bytes : nat;
  barriers : nat
}.

Definition funds need remaining :=
  (write_requests need <=? write_requests remaining) &&
  (write_bytes need <=? write_bytes remaining) &&
  (barriers need <=? barriers remaining).

(* Both span copies must match I1. The ordinary receipt copies must
   still settle on R0. Retained ranges are checked separately from I/O
   credit: even unlimited I/O cannot make overlapping space usable. *)
Definition issue_witness custody checked current left_i1 right_i1 settled_r0
    carries_retirement funded_ranges need remaining :=
  match custody with
  | RetainedWriter epoch =>
      (epoch =? checked_epoch checked) && same_binding (checked_binding checked) current &&
      exact_coverage checked && left_i1 && right_i1 && settled_r0 &&
      carries_retirement && funded_ranges && funds need remaining
  | _ => false
  end.

Theorem witness_requires_current_coverage_and_funded_transition custody checked current
    left right r0 retirement ranges need remaining :
  issue_witness custody checked current left right r0 retirement ranges need remaining = true ->
  custody = RetainedWriter (checked_epoch checked) /\ checked_binding checked = current /\
  exact_coverage checked = true /\ left = true /\ right = true /\ r0 = true /\
  retirement = true /\ ranges = true /\
  write_requests need <= write_requests remaining /\
  write_bytes need <= write_bytes remaining /\ barriers need <= barriers remaining.
Proof.
  destruct custody; simpl; try discriminate.
  unfold funds. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[[[[[[[Epoch Bound] Coverage] L] R] R0] Retire] Ranges] [[Req Bytes] Sync]].
  apply same_binding_exact in Bound. apply Nat.leb_le in Req, Bytes, Sync.
  now subst.
Qed.

Example a_new_owner_cannot_reuse_old_coverage :
  let actual := Bind 1 4 8 9 in
  issue_witness (RetainedWriter 3) (Checked 2 actual true) actual
    true true true true true (Fund 3 12 3) (Fund 3 12 3) = false.
Proof. reflexivity. Qed.

Example complete_pair_still_needs_retirement_and_enough_barriers :
  let actual := Bind 1 4 8 9 in
  let current := Checked 2 actual true in
  issue_witness (RetainedWriter 2) current actual true true true false true
    (Fund 3 12 3) (Fund 3 12 3) = false /\
  issue_witness (RetainedWriter 2) current actual true true true true true
    (Fund 3 12 3) (Fund 3 12 2) = false /\
  issue_witness (RetainedWriter 2) current actual true true true true true
    (Fund 3 12 3) (Fund 3 12 3) = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions witness_requires_current_coverage_and_funded_transition.
End PreWitness.

Module SelectableCompletion.

(* Exact identities stand for authenticated bytes. The two self rows are
   checked separately from the projected inventory. The inspection shape
   never authorizes R1, even if its payload matches the same operation. *)
Inductive shape := Inspection | Typed (binding : nat).
Inductive span := Prepare | Reclaimed | HandoffSettled.

Definition may_select candidate expected installed verified :=
  match candidate with
  | Inspection => false
  | Typed binding => (binding =? expected) && installed && verified
  end.

Theorem only_the_exact_verified_typed_candidate_selects candidate expected installed verified :
  may_select candidate expected installed verified = true ->
  candidate = Typed expected /\ installed = true /\ verified = true.
Proof.
  destruct candidate; simpl; try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. intros [[-> I] V]. auto.
Qed.

(* Cold observation only. The expected binding was authenticated before
   reclaim, independently of the selected bytes. A verified receipt is
   necessary but cannot turn a different closing stream into that binding. *)
Definition observes_reclaimed candidate expected member receipt projected geometry :=
  may_select candidate expected member (receipt && projected && geometry).

Theorem reclaimed_observation_requires_the_exact_typed_root
    candidate expected member receipt projected geometry :
  observes_reclaimed candidate expected member receipt projected geometry = true ->
  candidate = Typed expected /\ member = true /\ receipt = true /\
  projected = true /\ geometry = true.
Proof.
  unfold observes_reclaimed. intro H.
  apply only_the_exact_verified_typed_candidate_selects in H.
  rewrite !andb_true_iff in H. tauto.
Qed.

Example a_valid_receipt_does_not_authorize_a_different_closure :
  observes_reclaimed (Typed 4) 5 true true true true = false.
Proof. reflexivity. Qed.

Example a_valid_receipt_does_not_authorize_a_different_projection :
  observes_reclaimed (Typed 5) 5 true true false true = false.
Proof. reflexivity. Qed.

(* This is permission to omit the inline binding from a new root, not to
   delete R1. A retained R1 has its evidence in the same authenticated body. *)
Definition may_omit_from_successor selected reverified :=
  match selected with HandoffSettled => reverified | _ => false end.

Theorem omission_requires_verified_handoff selected reverified :
  may_omit_from_successor selected reverified = true ->
  selected = HandoffSettled /\ reverified = true.
Proof. destruct selected; simpl; intuition discriminate. Qed.

Print Assumptions only_the_exact_verified_typed_candidate_selects.
Print Assumptions reclaimed_observation_requires_the_exact_typed_root.
Print Assumptions omission_requires_verified_handoff.
End SelectableCompletion.
