(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations CommittedWrite PoolApply Rename.

(* One canonical root directory, addressed by the already bound filesystem
   dataset. A rename command presents its exact committed prefix position,
   digest and logical predecessor. The root/command hashes abstract exact
   identities; the model does not check the TLS or receipt encodings. *)
Definition decide committed book who grant pos digest base next image :=
  if committed : bool then
    let '(state, result) := apply_write book who grant pos digest base next image in
    (state, Some result)
  else (image, None).

Theorem no_rename_from_uncommitted_suffix book who grant pos digest base next image :
  decide false book who grant pos digest base next image = (image, None).
Proof. reflexivity. Qed.

Theorem committed_rename_decision_exact book who grant pos digest base next image state result :
  saved image = None ->
  decide true book who grant pos digest base next image = (state, Some result) ->
  code result = Written <->
    writer_open book who grant = true /\ base = current image /\ current state = next.
Proof.
  intros S H. unfold decide, apply_write in H. rewrite S in H.
  destruct (writer_open book who grant) eqn:W;
    destruct (Nat.eqb_spec base (current image)); inversion H; simpl; intuition congruence.
Qed.

Theorem remembered_rename_never_applies_twice book who grant newpos digest base next image old :
  saved image = Some (digest, old) ->
  decide true book who grant newpos digest base next image = (image, Some old).
Proof. intros H. unfold decide. now rewrite (saved_result_survives_retry _ _ _ _ _ _ _ _ _ H). Qed.

(* A root-changing plain rename uses the existing local planner. Kernel
   handles track inode identities, not the directory binding that moved.
   Publication must bind the directory and any inode edits to the same
   applied stamp; readers do not observe the staged map. *)
Theorem decided_rename_moves_only_the_named_binding
    (d : nat -> option nat) src dst ino book who grant pos digest base next image state result :
  saved image = None ->
  decide true book who grant pos digest base next image = (state, Some result) ->
  code result = Written ->
  d src = Some ino ->
  plan Replace (classify Nat.eq_dec ino (d dst)) = Move ->
  let after := stage Nat.eq_dec Move d src dst in
  writer_open book who grant = true /\ base = current image /\ current state = next /\
  after src = None /\ after dst = Some ino /\
  (forall other, other <> src -> other <> dst -> after other = d other).
Proof.
  intros S D R Src MovePlan.
  apply (committed_rename_decision_exact _ _ _ _ _ _ _ _ _ _ S D) in R.
  exact (conj (proj1 R) (conj (proj1 (proj2 R)) (conj (proj2 (proj2 R))
    (move_observations Nat.eq_dec Nat.eq_dec Replace d src dst ino Src MovePlan)))).
Qed.

(* A kernel cache-domain pin is discharged only after verified teardown.
   Model cooperative return; an external fencer would have to provide the
   same pin-discharge guarantee, not change this predicate on timeout. *)
Definition retire_mount h b who grant :=
  if can_return h grant then returned b who grant else b.

Theorem live_mount_pin_retains_reservation h b who grant pin events :
  pinned h grant pin -> Forall (fun e => ~ discharges e grant pin) events ->
  retire_mount (run events h) b who grant = b.
Proof. intros P L. unfold retire_mount. now rewrite (cannot_return_undrained _ _ _ _ P L). Qed.

Theorem live_mount_pin_excludes_successor h book who old_grant pin events old successor :
  pinned h old_grant pin -> Forall (fun e => ~ discharges e old_grant pin) events ->
  In old (rows book) -> right (issued old) = Write ->
  acquire (retire_mount (run events h) book who old_grant) successor Write = None.
Proof.
  intros P L I W. rewrite (live_mount_pin_retains_reservation _ _ _ _ _ _ P L).
  unfold acquire. destruct (forallb _ _) eqn:E; [|reflexivity].
  apply (proj1 (forallb_forall _ _) E old) in I.
  unfold pair_ok in I; rewrite W, andb_false_r in I; discriminate.
Qed.

(* Publish only after a successful mutation occupies the same exact stamp
   in the replay projection and in the member's selected applied chain.
   Reopen has to verify that chain; an unverified root hash alone is not
   evidence. Here the index is a position in the successful projection,
   not a Raft log index; the latter is inside the stamp. *)
Definition may_reply base selected stored committed ordinal expected :=
  match recover base selected stored committed, nth_error stored ordinal with
  | Some _, Some observed => stamp_eq observed expected
  | _, _ => false
  end.

Theorem rename_ack_has_exact_applied_stamp base selected stored committed ordinal expected :
  may_reply base selected stored committed ordinal expected = true ->
  selected = root_of base stored /\
  nth_error stored ordinal = Some expected /\
  nth_error committed ordinal = Some expected.
Proof.
  unfold may_reply. destruct (recover base selected stored committed) as [suffix|] eqn:C;
    [|discriminate]. destruct (nth_error stored ordinal) as [s|] eqn:M; [|discriminate].
  intros E. apply stamp_eq_exact in E; subst s. apply replay_suffix_only in C as [R ->].
  split; [exact R|]. split; [reflexivity|].
  rewrite nth_error_app1; [exact M|].
  apply nth_error_Some; rewrite M; discriminate.
Qed.

(* File writes in this profile replace bytes only inside the old file.
   The same authority and exact-outcome projection applies to this edit. *)
Definition overwrite (bytes patch : list nat) offset :=
  firstn offset bytes ++ patch ++ skipn (offset + length patch) bytes.

Theorem overwrite_preserves_length bytes patch offset :
  offset + length patch <= length bytes ->
  length (overwrite bytes patch offset) = length bytes.
Proof.
  intro H. unfold overwrite. repeat rewrite length_app.
  rewrite firstn_length_le by lia. rewrite length_skipn. lia.
Qed.

Theorem written_receipt_does_not_repeat_byte_edit book who grant newpos digest base next image old :
  saved image = Some (digest, old) ->
  decide true book who grant newpos digest base next image = (image, Some old).
Proof. apply remembered_rename_never_applies_twice. Qed.

Definition resize (bytes : list nat) size :=
  firstn size (bytes ++ repeat 0 (size - length bytes)).

Theorem resized_length bytes size : length (resize bytes size) = size.
Proof.
  unfold resize. rewrite firstn_length_le; [reflexivity|].
  rewrite length_app, repeat_length. lia.
Qed.

Theorem resize_shrink_keeps_prefix bytes size :
  size <= length bytes -> resize bytes size = firstn size bytes.
Proof. intro H. unfold resize. replace (size - length bytes) with 0 by lia.
  simpl. now rewrite app_nil_r. Qed.

Theorem resize_grow_adds_only_zeroes bytes size :
  length bytes <= size -> resize bytes size = bytes ++ repeat 0 (size - length bytes).
Proof. intro H. unfold resize. apply firstn_all2.
  rewrite length_app, repeat_length. lia. Qed.

(* Staged append-only dependencies are not selected roots. A bulk data
   barrier and exact Join confirmations precede writing either witness. *)
Inductive rename_cut := Preparing | DataStable | JoinsConfirmed | BackupStable | BothStable.
Definition visible_batch (p : rename_cut) (prior next : nat * nat) :=
  match p with BackupStable | BothStable => next | _ => prior end.
Definition batch_credits (changes_inode_table : bool) :=
  if changes_inode_table then 6 else 5.
Definition batch_stage (credits : nat) table_change committed exact :=
  committed && exact && (batch_credits table_change <=? credits).
Definition batch_ack (p : rename_cut) :=
  match p with BothStable => true | _ => false end.

Theorem unconfirmed_dependencies_do_not_select_rename p prior next :
  (p = Preparing \/ p = DataStable \/ p = JoinsConfirmed) ->
  visible_batch p prior next = prior.
Proof. intros [-> | [-> | ->]]; reflexivity. Qed.

Theorem rename_batch_selects_exact_root_and_cursor p prior root cursor :
  batch_ack p = true -> p = BothStable /\ visible_batch p prior (root, cursor) = (root, cursor).
Proof. destruct p; simpl; try discriminate; auto. Qed.

Theorem rename_batch_reserves_frame_and_join_credits credits table_change committed exact :
  batch_stage credits table_change committed exact = true ->
  committed = true /\ exact = true /\ batch_credits table_change <= credits.
Proof.
  unfold batch_stage. rewrite !andb_true_iff, Nat.leb_le. tauto.
Qed.

(* Unlike a simple rename, a byte edit always stages both data and an inode
   table, in addition to the manifest, lifecycle cursor, catalog, allocator. *)
Definition byte_edit_stage (credits : nat) committed exact :=
  committed && exact && ((2 + 4) <=? credits).

Theorem byte_edit_batch_requires_six_frames credits committed exact :
  byte_edit_stage credits committed exact = true ->
  committed = true /\ exact = true /\ 6 <= credits.
Proof. unfold byte_edit_stage. rewrite !andb_true_iff, Nat.leb_le. tauto. Qed.

Theorem byte_edit_ack_selects_complete_root_and_cursor p prior root cursor :
  batch_ack p = true -> p = BothStable /\ visible_batch p prior (root, cursor) = (root, cursor).
Proof. apply rename_batch_selects_exact_root_and_cursor. Qed.

(* The outcome chosen by the admitting leader is itself replicated. A
   refusal consumes the request, not the physical credit or apply cursor. *)
Inductive space_choice := PublishEdit | RefuseEdit.
Definition choose_space demand available :=
  if demand <=? available then PublishEdit else RefuseEdit.
Definition apply_space_decision committed exact choice (current successor : nat * nat) :=
  if committed && exact then
    match choice with
    | PublishEdit => (successor, Some true)
    | RefuseEdit => (current, Some false)
    end else (current, None).

Theorem no_credit_commits_refusal_not_edit demand available current successor :
  available < demand ->
  apply_space_decision true true (choose_space demand available) current successor
    = (current, Some false).
Proof. intro H. unfold choose_space. apply Nat.leb_gt in H. now rewrite H. Qed.

Theorem storage_full_requires_committed_exact_decision committed exact choice current successor root :
  apply_space_decision committed exact choice current successor = (root, Some false) ->
  committed = true /\ exact = true /\ choice = RefuseEdit /\ root = current.
Proof.
  unfold apply_space_decision. destruct (committed && exact) eqn:E; [|discriminate].
  apply andb_true_iff in E. destruct choice; [discriminate|]. intros [= <-]. tauto.
Qed.

(* Fixed-roster admission. Each ceiling is an absolute frame
   position in the same logical edit history, backed by a durable reservation
   net of recovery overhead. Only first successful edits advance spent.
   This model assumes the physical reservation and its binding to that history. *)
Definition replay_floor a b c := Nat.min a (Nat.min b c).
Definition replay_choice a b c spent demand :=
  choose_space (spent + demand) (replay_floor a b c).

Example leader_credit_can_strand_follower :
  choose_space 6 12 = PublishEdit /\ replay_choice 12 5 12 0 6 = RefuseEdit.
Proof. split; reflexivity. Qed.

(* Membership stores absolute limits, already net of any reserve. *)
Definition enrolled_limit (a b c : option (nat * nat)) :=
  match a, b, c with
  | Some (i,x), Some (j,y), Some (k,z) =>
      if negb ((i =? j) || (i =? k) || (j =? k))
      then Some (replay_floor x y z) else None
  | _, _, _ => None
  end.

Theorem enrolled_limit_requires_distinct_journals a b c limit :
  enrolled_limit a b c = Some limit ->
  exists i j k x y z, a = Some (i,x) /\ b = Some (j,y) /\ c = Some (k,z) /\
    i <> j /\ i <> k /\ j <> k /\ limit = replay_floor x y z.
Proof.
  destruct a as [[i x]|], b as [[j y]|], c as [[k z]|]; simpl; try discriminate.
  destruct (negb _) eqn:E; [|discriminate]. intros [= <-].
  apply negb_true_iff in E. rewrite !orb_false_iff, !Nat.eqb_neq in E.
  exists i, j, k, x, y, z. tauto.
Qed.

Definition charge_edit (remaining demand : nat) (first_success : bool) :=
  if first_success then
    if demand <=? remaining then Some (remaining - demand) else None
  else Some remaining.

Theorem admitted_charge_conserves_ceiling initial spent demand remaining :
  spent <= initial ->
  charge_edit (initial - spent) demand true = Some remaining ->
  spent + demand + remaining = initial.
Proof.
  unfold charge_edit. destruct (Nat.leb_spec demand (initial - spent));
    intros S E; [injection E; lia|discriminate].
Qed.

Theorem retry_or_refusal_preserves_charge remaining demand :
  charge_edit remaining demand false = Some remaining.
Proof. reflexivity. Qed.

Theorem enrollment_shortfall_exceeds_recorded_limit initial spent demand extra :
  spent <= initial -> charge_edit (initial - spent) demand true = None ->
  initial < spent + demand + extra.
Proof.
  unfold charge_edit. destruct (Nat.leb_spec demand (initial - spent));
    intros; [discriminate|lia].
Qed.

Theorem replay_admission_exact a b c spent demand :
  replay_choice a b c spent demand = PublishEdit <->
  spent + demand <= a /\ spent + demand <= b /\ spent + demand <= c.
Proof.
  unfold replay_choice, choose_space, replay_floor.
  destruct (spent + demand <=? Nat.min a (Nat.min b c)) eqn:H.
  - apply Nat.leb_le in H. split; [lia|reflexivity].
  - apply Nat.leb_gt in H. split; [discriminate|lia].
Qed.

(* Gross frames are private. The net quote covers either the general
   interrupt bound or one successful edit with both cuts at that edit.
   See interrupted_suffix_bound and repeated_retry_funds_suffix in
   local-allocator/VoterAppendWindow.v. Only first successes occur in ds. *)
Definition two_cut_offer (free : nat) :=
  Nat.max (free - 66) (Nat.min 6 ((free - 34) / 2)).

Definition replay_cost (ds : list nat) :=
  match ds with
  | nil => 0
  | d :: nil => 32 + 2 * S d
  | _ => list_sum ds + 66
  end.

Theorem two_cut_offer_funds_edits free ds :
  Forall (fun n => 5 <= n /\ n <= 6) ds ->
  list_sum ds <= two_cut_offer free -> replay_cost ds <= free.
Proof.
  unfold two_cut_offer. destruct ds as [|a [|b rest]].
  - intros. apply Nat.le_0_l.
  - intros H Sum. inversion H as [|? ? [A B] _]; subst.
    change (a + 0 <= Nat.max (free - 66) (Nat.min 6 ((free - 34) / 2))) in Sum.
    change (32 + 2 * (1 + a) <= free).
    pose proof (Nat.Div0.mul_div_le (free - 34) 2). lia.
  - intros H Sum. inversion H as [|? ? [A _] T]; subst.
    inversion T as [|? ? [B _] _]; subst.
    change (a + (b + list_sum rest) <= Nat.max (free - 66) (Nat.min 6 ((free - 34) / 2))) in Sum.
    change (a + (b + list_sum rest) + 66 <= free). lia.
Qed.

Theorem two_cut_smallest_funds_each free a b ds :
  Forall (fun n => 5 <= n /\ n <= 6) ds ->
  list_sum ds <= replay_floor a (two_cut_offer free) b ->
  replay_cost ds <= free.
Proof. unfold replay_floor. intros H Sum. apply two_cut_offer_funds_edits; [exact H|lia]. Qed.

Example two_cut_offline_boundary :
  replay_choice 100 (two_cut_offer 108) 100 36 6 = PublishEdit /\
  replay_choice 100 (two_cut_offer 107) 100 36 6 = RefuseEdit /\
  two_cut_offer 46 = 6 /\ two_cut_offer 45 = 5 /\ two_cut_offer 44 = 5.
Proof. repeat split; reflexivity. Qed.

(* Both promises cover possible continuations of the same applied
   prefix. The larger one must still fit from a verified cold start.
   No assumption that a new promise can be released on a timeout. *)
Theorem pending_limits_fund_either applied old proposed free ds :
  Nat.max old proposed <= applied + two_cut_offer free ->
  Forall (fun n => 5 <= n /\ n <= 6) ds ->
  (applied + list_sum ds <= old \/ applied + list_sum ds <= proposed) ->
  replay_cost ds <= free.
Proof. intros H D C. apply two_cut_offer_funds_edits; [exact D|lia]. Qed.

(* Reprice the remaining append arena with the same two-cut rule.
   An increase over genesis can only come from the single-edit term.
   [need] includes every missed edit as well as the new request. *)
Theorem append_renewal_gain initial applied free need :
  applied + free <= initial -> 5 <= need ->
  two_cut_offer initial < applied + need ->
  (need <= two_cut_offer free <-> need <= 6 /\ 34 + 2 * need <= free).
Proof.
  intros Space Min Gain. unfold two_cut_offer in *.
  pose proof (Nat.div_mod (free - 34) 2 ltac:(lia)).
  pose proof (Nat.mod_upper_bound (free - 34) 2 ltac:(lia)). lia.
Qed.

(* This bound still applies at the last of any number of renewals.
   Lost frames include abandoned ranges and extra allocator frames. *)
Theorem append_renewal_total initial applied free lost need :
  applied + free + lost <= initial -> 5 <= need ->
  two_cut_offer initial < applied + need -> need <= two_cut_offer free ->
  applied + need + lost + 39 <= initial /\
  applied + need + lost <= two_cut_offer initial + 27.
Proof.
  intros Space Min Gain Fits.
  apply (append_renewal_gain initial applied free need ltac:(lia) Min Gain) in Fits.
  unfold two_cut_offer. lia.
Qed.

Example append_renewal_boundary :
  two_cut_offer 108 = 42 /\ 42 + two_cut_offer 66 = 48 /\
  36 + two_cut_offer 72 = 42 /\
  38 + two_cut_offer 44 = 43 /\ 38 + two_cut_offer 43 = 42.
Proof. repeat split; reflexivity. Qed.

(* In a flat reclaimable voter each successor shares all but its batch
   with the predecessor. No command grows the seed graph. The allocator
   can use a prefix hole for takeover, and any unmarked slots afterwards.
   None denotes an unbounded cumulative offer, not an unknown member. *)
Definition reuse_offer (live prefix arena : nat) : option nat :=
  if prefix <? live + 7 then Some 0
  else if arena <? live + 12 then Some (arena - live) else None.

Definition reuse_admits live prefix arena spent demand :=
  match reuse_offer live prefix arena with
  | Some limit => spent + demand <= limit
  | None => True
  end.

(* Warm: the preceding edit has already been charged. Cold: repair
   leaves two views, possibly including the pre-enrollment lifecycle
   and allocator, or an interrupted takeover. One prefix hole suffices
   to publish the next allocator. The first edit then faces at most
   one extra allocator, independent of the preceding charge. *)
Theorem reuse_peak_funds_next live prefix arena spent previous demand warm cold :
  prefix <= arena -> 0 < demand <= 6 -> previous <= 6 -> previous <= spent ->
  warm <= live + previous -> cold <= live + 6 ->
  reuse_admits live prefix arena spent demand ->
  warm + demand <= arena /\ cold < prefix /\ live + 1 + demand <= arena.
Proof.
  unfold reuse_admits, reuse_offer. destruct (Nat.ltb_spec prefix (live + 7)); [lia|].
  destruct (Nat.ltb_spec arena (live + 12)); lia.
Qed.

Theorem reuse_mixed_batch_exact marked frontier arena demand :
  marked <= frontier -> frontier <= arena ->
  (demand - (frontier - marked) <= arena - frontier <-> marked + demand <= arena).
Proof. lia. Qed.

Example reuse_one_file_peak :
  ~ reuse_admits 7 16 18 6 6 /\ reuse_admits 7 16 18 6 5 /\
  reuse_offer 7 16 19 = None /\ reuse_offer 7 13 19 = Some 0.
Proof. unfold reuse_admits, reuse_offer. simpl. repeat split; lia. Qed.

(* A lagging member may have applied only a prefix. Never reset demand
   to zero at a change of leader or subtract only the latest operation. *)
Fixpoint replay_spent a b c spent (edits : list nat) :=
  match edits with
  | nil => spent
  | demand :: rest =>
      let next := match replay_choice a b c spent demand with
                  | PublishEdit => spent + demand
                  | RefuseEdit => spent
                  end in
      replay_spent a b c next rest
  end.

Theorem replay_funds_whole_suffix a b c spent edits applied ceiling :
  spent <= replay_floor a b c -> applied <= spent -> replay_floor a b c <= ceiling ->
  applied + (replay_spent a b c spent edits - applied) <= ceiling.
Proof.
  revert spent. induction edits as [|d rest IH]; intros spent F A C; simpl.
  - lia.
  - destruct (replay_choice a b c spent d) eqn:E.
    + apply replay_admission_exact in E. apply IH; unfold replay_floor in *; lia.
    + now apply IH.
Qed.

(* The selected prefix is already charged. Each row of the remaining
   local committed suffix either subtracts the first authorized edit's
   frames, or leaves the enrollment limit unchanged. No later membership
   entry can reset that limit. The wide path prices every position at max. *)
Inductive suffix_charge (largest : nat) : nat -> list nat -> nat -> Prop :=
| suffix_done credit : suffix_charge largest credit nil credit
| suffix_row credit demand first next rest final :
    demand <= largest -> charge_edit credit demand first = Some next ->
    suffix_charge largest next rest final ->
    suffix_charge largest credit ((if first then demand else 0) :: rest) final.

Theorem projected_suffix_cost largest credit rows final :
  suffix_charge largest credit rows final ->
  credit = list_sum rows + final /\ list_sum rows <= length rows * largest.
Proof.
  induction 1 as [|credit demand first next rest final D C T IH]; simpl; [lia|].
  unfold charge_edit in C. destruct first; simpl in *.
  - destruct (Nat.leb_spec demand credit); [injection C; lia|discriminate].
  - injection C; lia.
Qed.

(* Space is measured after the single takeover. Even when takeover itself
   has no room, zero charge is safe: there will be no member append. *)
Definition suffix_admitted largest positions credit final space :=
  (positions * largest <=? space) || (credit - final <=? space).

Theorem cold_suffix_admission_exact largest credit rows final space :
  suffix_charge largest credit rows final ->
  suffix_admitted largest (length rows) credit final space = true <->
  list_sum rows <= space.
Proof.
  intros H. apply projected_suffix_cost in H.
  unfold suffix_admitted. rewrite Bool.orb_true_iff, !Nat.leb_le. lia.
Qed.

Theorem admitted_suffix_funds_every_batch largest credit first rest final space :
  suffix_charge largest credit (first ++ rest) final ->
  suffix_admitted largest (length (first ++ rest)) credit final space = true ->
  list_sum first <= space /\ list_sum rest <= space - list_sum first.
Proof.
  intros H. rewrite (cold_suffix_admission_exact _ _ _ _ _ H).
  rewrite list_sum_app. lia.
Qed.

(* A whole batch can reuse holes in the committed prefix. Frames named by
   either retained graph are out of scope, even when the new graph drops
   those references. An abandoned suffix is not itself a free-slot mark. *)
Definition edit_slot prior tip frontier pos :=
  (pos <? frontier) && negb (existsb (Nat.eqb pos) (prior ++ tip)).

Theorem edit_slot_excludes_both_retained_graphs prior tip frontier pos :
  edit_slot prior tip frontier pos = true ->
  pos < frontier /\ ~ In pos prior /\ ~ In pos tip.
Proof.
  unfold edit_slot. intros H. apply andb_true_iff in H as [F S].
  apply Nat.ltb_lt in F. apply negb_true_iff in S. split; [exact F|].
  assert (X : ~ In pos (prior ++ tip)).
  { intro I. assert (existsb (Nat.eqb pos) (prior ++ tip) = true) as Y.
    { apply existsb_exists. exists pos. split; [exact I|apply Nat.eqb_refl]. }
    congruence. }
  rewrite in_app_iff in X. tauto.
Qed.

(* Proposed renewal, not a second membership entry. Each authenticated
   offer binds one roster slot (including member and journal), its last
   selected generation and the exact applied history behind its cursor.
   Net frames must remain reserved from that prefix through replay. *)
Record replay_offer := ReplayOffer {
  binding : nat; generation : nat; applied_edits : list stamp; net_frames : nat
}.

Section Renewal.
Variable cost : stamp -> nat.
Definition prefix_charge xs := list_sum (map cost xs).
Definition offered_limit o := prefix_charge (applied_edits o) + net_frames o.

Definition bound_offer slot gen history o :=
  if (binding o =? slot) && (generation o =? gen) then
    match consume (applied_edits o) history with
    | Some _ => Some (slot, offered_limit o)
    | None => None
    end
  else None.

Definition matches_offer slot gen history o :=
  binding o = slot /\ generation o = gen /\
  exists suffix, history = applied_edits o ++ suffix.

Lemma bound_offer_exact slot gen history o id cap :
  bound_offer slot gen history o = Some (id, cap) ->
  id = slot /\ cap = offered_limit o /\ matches_offer slot gen history o.
Proof.
  unfold bound_offer, matches_offer. destruct (_ && _) eqn:E; [|discriminate].
  destruct (consume _ _) eqn:C; [|discriminate].
  apply andb_true_iff in E. rewrite !Nat.eqb_eq in E.
  apply consumed_exact_prefix in C. intros [= <- <-]. intuition eauto.
Qed.

(* Apply one committed renewal. None means leave the previous generation
   and its limit alone. Charge is a property of the history, not the limit. *)
Definition renew i j k gen history a b c :=
  match enrolled_limit (bound_offer i gen history a) (bound_offer j gen history b)
                       (bound_offer k gen history c) with
  | Some limit => if prefix_charge history <=? limit then Some (S gen, limit) else None
  | None => None
  end.

Theorem renewal_selection_exact i j k gen history a b c next limit :
  renew i j k gen history a b c = Some (next, limit) ->
  next = S gen /\ i <> j /\ i <> k /\ j <> k /\
  matches_offer i gen history a /\ matches_offer j gen history b /\
  matches_offer k gen history c /\ prefix_charge history <= limit /\
  limit = replay_floor (offered_limit a) (offered_limit b) (offered_limit c).
Proof.
  unfold renew. destruct (enrolled_limit _ _ _) as [n|] eqn:E; [|discriminate].
  destruct (prefix_charge history <=? n) eqn:F; [|discriminate].
  apply Nat.leb_le in F. intros [= <- <-].
  apply enrolled_limit_requires_distinct_journals in E as
    (p & q & r & x & y & z & A & B & C & D).
  apply bound_offer_exact in A as [-> [-> A]].
  apply bound_offer_exact in B as [-> [-> B]].
  apply bound_offer_exact in C as [-> [-> C]]. tauto.
Qed.

Theorem renewal_not_additive i j k gen history a b c next limit later :
  renew i j k gen history a b c = Some (next, limit) ->
  renew i j k next later a b c = None.
Proof.
  intro H. apply renewal_selection_exact in H as [-> [_ [_ [_ [[_ [G _]] _]]]]].
  assert (old : (generation a =? S gen) = false) by (apply Nat.eqb_neq; lia).
  unfold renew, bound_offer. rewrite old, andb_false_r. reflexivity.
Qed.

(* The cold path must subtract cumulative charges, not the remaining
   balances: the latter may have increased at a renewal in the gap. *)
Theorem renewal_suffix_cost prefix suffix :
  prefix_charge (prefix ++ suffix) - prefix_charge prefix = prefix_charge suffix.
Proof. unfold prefix_charge. rewrite map_app, list_sum_app. lia. Qed.

(* This applies to each of the three offers by renewal_selection_exact.
   An offline voter must fund both the existing gap and all admitted
   first successes before the next renewal, regardless of leader changes. *)
Theorem renewal_covers_offline_voter slot gen history o limit edits :
  matches_offer slot gen history o ->
  prefix_charge history <= limit -> limit <= offered_limit o ->
  exists suffix, history = applied_edits o ++ suffix /\
    prefix_charge suffix +
      (replay_spent limit limit limit (prefix_charge history) edits - prefix_charge history)
    <= net_frames o.
Proof.
  intros [_ [_ [suffix E]]] H C. exists suffix. split; [exact E|].
  assert (F : replay_floor limit limit limit = limit) by (unfold replay_floor; lia).
  pose proof (replay_funds_whole_suffix limit limit limit (prefix_charge history)
                edits (prefix_charge history) limit) as B.
  rewrite F in B. specialize (B H (Nat.le_refl _) (Nat.le_refl _)).
  unfold offered_limit in C. subst history. unfold prefix_charge in *.
  rewrite map_app, list_sum_app in *. lia.
Qed.
End Renewal.

(* Six equal-root edits. The second voter offers 12 from the fifth edit.
   One batch is already owed. A different stamp at the same root cannot
   be substituted for that prefix, even with ample space. *)
Example renewal_lag_and_stale_prefix :
  let row n := Stamp n 1 n 7 7 in
  let prior := row 1 :: row 2 :: row 3 :: row 4 :: row 5 :: nil in
  let history := prior ++ row 6 :: nil in
  let select cursor net := renew (fun _ => 6) 1 2 3 0 history
    (ReplayOffer 1 0 history 24) (ReplayOffer 2 0 cursor net) (ReplayOffer 3 0 history 24) in
  select prior 12 = Some (1, 42) /\ replay_spent 60 42 60 36 (6 :: 6 :: nil) = 42 /\
  select prior 5 = None /\ select (Stamp 1 1 99 7 7 :: tl prior) 24 = None.
Proof. repeat split; reflexivity. Qed.

(* The burned Linux FUSE scope cannot serve again. The local, non-rollback
   arm binds the scope, seed, leaf and grant; its locked description covers
   the live attachment. Kernel/guest ownership cannot create such an arm.
   These are I/O premises, not consequences of the following predicates. *)
Definition stopped_fuse_may_prepare exact_arm exclusive fuse_carrier :=
  exact_arm && exclusive && fuse_carrier.
Definition stopped_fuse_may_checkpoint exact_arm exclusive fuse_carrier exact_recall committed :=
  stopped_fuse_may_prepare exact_arm exclusive fuse_carrier && exact_recall && committed.

Theorem crash_return_needs_exact_stopped_fuse arm exclusive carrier recall committed :
  stopped_fuse_may_checkpoint arm exclusive carrier recall committed = true ->
  arm = true /\ exclusive = true /\ carrier = true /\ recall = true /\ committed = true.
Proof.
  unfold stopped_fuse_may_checkpoint, stopped_fuse_may_prepare.
  repeat rewrite andb_true_iff. intuition.
Qed.

Theorem live_fuse_cannot_prepare_crash_return arm carrier :
  stopped_fuse_may_prepare arm false carrier = false.
Proof. unfold stopped_fuse_may_prepare. now rewrite andb_false_r. Qed.

(* A burned FUSE incarnation publishes its local custody before sending
   either acquisition request. The operator supplies a candidate serial,
   but only the exact, authenticated reservation may yield a recall. The
   arm does not prove acquisition or even that a request was sent. *)
Inductive fuse_start := Unarmed | Armed | Requested | Serving | Stopped.
Inductive fuse_step : fuse_start -> fuse_start -> Prop :=
| arm_start : fuse_step Unarmed Armed
| start_request : fuse_step Armed Requested
| receive_grant : fuse_step Requested Serving
| stop_armed : fuse_step Armed Stopped
| stop_requested : fuse_step Requested Stopped
| stop_serving : fuse_step Serving Stopped.

Theorem request_requires_published_arm before :
  fuse_step before Requested -> before = Armed.
Proof. intro H. now inversion H. Qed.

Theorem stopped_incarnation_cannot_reattach after : ~ fuse_step Stopped after.
Proof. intro H. inversion H. Qed.

Definition pick_crash_grant (book : Reservations.book) who requested :=
  existsb (fun row => exact who requested row &&
    match right (issued row) with Write => true | Read => false end) (rows book).

Theorem recovery_does_not_infer_a_grant_from_an_arm book who requested :
  pick_crash_grant book who requested = true ->
  exists row, In row (rows book) /\ exact who requested row = true /\ right (issued row) = Write.
Proof.
  unfold pick_crash_grant. rewrite existsb_exists.
  intros (row & InRow & H). apply andb_true_iff in H as [E W].
  exists row. destruct (right (issued row)); simpl in W; auto; discriminate.
Qed.

(* Raft assigns the recalled reservation and filesystem edit commands a
   single application order. The root at recall already includes every
   earlier successful edit. Even a command admitted before recall but
   ordered after it cannot change that root. A duplicate may still yield
   the exact earlier receipt, which cannot change the image either. *)
Theorem recalled_filesystem_prefix_survives_late_edit book who grant pos digest base next image state result :
  decide true (start_recall book who grant) who grant pos digest base next image = (state, Some result) ->
  current state = current image.
Proof.
  unfold decide, apply_write. destruct (saved image) as [[saved_digest saved_reply]|];
    simpl; [destruct (Nat.eqb digest saved_digest), (Nat.eqb saved_digest digest)|rewrite marked_closed];
    intros H; inversion H; reflexivity.
Qed.
