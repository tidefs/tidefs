(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* An ARC lane is observed in MRU-to-LRU order. The keyed unlink and link
   operations must preserve that order for every other inode. This models the
   order/identity and weight contracts, not Rust hashing or link memory. *)
From Coq Require Import List Arith Lia Bool.
Import ListNotations.

Definition entry := (nat * nat)%type. (* inode key, weight *)
Definition lane := list entry.
Definition key (item : entry) := fst item.
Definition others (inode : nat) (xs : lane) :=
  filter (fun e => negb (Nat.eqb inode (key e))) xs.
Definition lookup (inode : nat) (xs : lane) :=
  find (fun e => Nat.eqb inode (key e)) xs.

(* The old ordered array removes the first matching position. *)
Fixpoint array_take (inode : nat) (xs : lane) : option entry * lane :=
  match xs with
  | [] => (None, [])
  | e :: tail =>
    if Nat.eqb inode (key e) then (Some e, tail)
    else let '(hit, rest) := array_take inode tail in (hit, e :: rest)
  end.

Lemma absent_preserves_order : forall xs inode,
  ~ In inode (map key xs) -> others inode xs = xs.
Proof.
  induction xs as [|e tail IH]; intros inode H; [reflexivity|].
  simpl in H. unfold others in *. simpl.
  destruct (Nat.eqb inode (key e)) eqn:Eq.
  - apply Nat.eqb_eq in Eq. exfalso. apply H. left. symmetry. exact Eq.
  - simpl. rewrite IH; [reflexivity|]. intro Hit. apply H. now right.
Qed.

Theorem keyed_unlink_matches_array : forall xs inode,
  NoDup (map key xs) -> array_take inode xs = (lookup inode xs, others inode xs).
Proof.
  induction xs as [|e tail IH]; intros inode H; [reflexivity|].
  simpl in H. inversion H as [|? ? NotIn Unique]; subst.
  unfold lookup, others in *. simpl.
  destruct (Nat.eqb inode (key e)) eqn:Eq.
  - simpl. apply Nat.eqb_eq in Eq. subst inode.
    change ((Some e, tail) = (Some e, others (key e) tail)); rewrite absent_preserves_order by assumption. reflexivity.
  - simpl. rewrite IH by assumption. reflexivity.
Qed.

Definition promote (take : nat -> lane -> option entry * lane)
    (inode : nat) (t1 t2 : lane) : option entry * (lane * lane) :=
  match take inode t1 with
  | (Some e, rest) => (Some e, (rest, e :: t2))
  | (None, _) =>
    match take inode t2 with
    | (Some e, rest) => (Some e, (t1, e :: rest))
    | (None, _) => (None, (t1, t2))
    end
  end.

Theorem indexed_promotion_preserves_hit_and_both_lanes : forall inode t1 t2,
  NoDup (map key t1) -> NoDup (map key t2) ->
  promote array_take inode t1 t2 =
  promote (fun id xs => (lookup id xs, others id xs)) inode t1 t2.
Proof.
  intros. unfold promote. rewrite (keyed_unlink_matches_array t1 inode) by assumption.
  destruct (lookup inode t1); [reflexivity|].
  now rewrite (keyed_unlink_matches_array t2 inode) by assumption.
Qed.

Definition weight (xs : lane) := fold_right (fun e total => snd e + total) 0 xs.

Theorem unlink_subtracts_only_the_found_weight : forall xs inode hit rest,
  array_take inode xs = (hit, rest) ->
  weight xs = weight rest + match hit with Some e => snd e | None => 0 end.
Proof.
  induction xs as [|e tail IH]; intros inode hit rest H; simpl in H.
  - inversion H. reflexivity.
  - destruct (Nat.eqb inode (key e)).
    + inversion H; subst. unfold weight. simpl. lia.
    + destruct (array_take inode tail) as [found kept] eqn:Take.
      inversion H; subst. specialize (IH inode hit kept Take).
      unfold weight in *; simpl. lia.
Qed.

Theorem evict_tail_or_rotate_preserves_prefix : forall (prefix : lane) e,
  rev (prefix ++ [e]) = e :: rev prefix /\
  weight (e :: prefix) = weight (prefix ++ [e]).
Proof.
  intros. split; [now rewrite rev_app_distr|].
  unfold weight. rewrite fold_right_app. simpl.
  induction prefix as [|x tail IH]; simpl in *; lia.
Qed.

Print Assumptions keyed_unlink_matches_array.
Print Assumptions indexed_promotion_preserves_hit_and_both_lanes.
Print Assumptions unlink_subtracts_only_the_found_weight.
Print Assumptions evict_tail_or_rotate_preserves_prefix.

(* The incoming resident count and payload are already planned. The allocator
   supplies retained capacity in bytes, independent of occupied cells. The
   external charge covers other uses of the same ledger. A denied refill
   publishes neither new backing nor a smaller resident set. *)
Definition funded_refill (limit external before after : nat) : nat :=
  if external + before + (after - before) <=? limit then after else before.

Theorem resident_refill_keeps_the_ledger_bounded : forall limit external before after,
  external + before <= limit ->
  external + funded_refill limit external before after <= limit.
Proof.
  intros. unfold funded_refill.
  destruct (_ <=? _) eqn:Funded; [apply Nat.leb_le in Funded; lia | lia].
Qed.

Theorem refused_backing_growth_keeps_the_previous_charge :
  forall limit external payload backing extra,
    external + payload + backing <= limit ->
    limit < external + payload + backing + extra ->
    funded_refill limit external (payload + backing) (payload + backing + extra)
      = payload + backing.
Proof.
  intros. unfold funded_refill.
  destruct (_ <=? _) eqn:Funded; [apply Nat.leb_le in Funded; lia | reflexivity].
Qed.

Print Assumptions resident_refill_keeps_the_ledger_bounded.
Print Assumptions refused_backing_growth_keeps_the_previous_charge.

(* A history record is a signal for the target weight, never a resident
   inode. Count misses once even if both histories carry the key. *)
Definition hit_count (inode : nat) (recent frequent : lane) :=
  match lookup inode recent, lookup inode frequent with
  | None, None => 0
  | _, _ => 1
  end.
Definition history_count (inode : nat) (recent frequent history : lane) :=
  match hit_count inode recent frequent, lookup inode history with
  | 0, Some _ => 1
  | _, _ => 0
  end.

Theorem history_signal_requires_miss : forall inode recent frequent history,
  history_count inode recent frequent history = 1 ->
  lookup inode recent = None /\ lookup inode frequent = None /\
  hit_count inode recent frequent = 0.
Proof.
  intros. unfold history_count, hit_count in *.
  destruct (lookup inode recent); destruct (lookup inode frequent);
    try discriminate; auto.
Qed.

(* Fold each counter separately under the Pool owner lock. A detached
   engine moves from the live sum to retired exactly once. *)
Definition arc_add (cap a b : nat) := Nat.min cap (a + b).
Theorem detach_preserves_activity : forall cap retired selected rest,
  arc_add cap retired (arc_add cap selected rest) =
  arc_add cap (arc_add cap retired selected) rest.
Proof. unfold arc_add. intros. lia. Qed.

Print Assumptions history_signal_requires_miss.
Print Assumptions detach_preserves_activity.

(* Fallback after failed growth: no earlier victim, one local clean slot,
   same or smaller final resident charge. History is funded separately. *)
Definition exchange_inode (prior clean : bool) (victim incoming backing next : nat) :=
  prior && clean && (victim <=? 2 * incoming) &&
  (incoming + next <=? victim + backing).

Theorem local_exchange_spends_only_resident_credit :
  forall prior clean victim incoming backing next rest external cap,
    exchange_inode prior clean victim incoming backing next = true ->
    external + rest + victim + backing <= cap ->
    prior = true /\ clean = true /\ victim <= 2 * incoming /\
    external + rest + incoming + next <= cap /\
    rest + incoming + next + (victim + backing - (incoming + next)) =
      rest + victim + backing.
Proof.
  intros. unfold exchange_inode in *.
  repeat rewrite Bool.andb_true_iff in *.
  repeat rewrite Nat.leb_le in *. intuition lia.
Qed.

Print Assumptions local_exchange_spends_only_resident_credit.

(* Borrow a projection of the same selected inode. The write buffer can
   extend file size, but does not change the attribute map. The projection
   covers name lists and selected values, including canonical ACL encoding. *)
Section AttributeProjection.
  Context {Attrs Reply : Type}.
  Definition stored_inode := (nat * Attrs)%type.
  Definition select_inode (resident dirty cold : option stored_inode) :=
    match resident, dirty with
    | Some r, _ => Some r
    | None, Some d => Some d
    | None, None => cold
    end.
  Definition extend_size (high : nat) (record : stored_inode) :=
    (Nat.max high (fst record), snd record).

  Theorem project_attributes_before_size_adjustment :
    forall (read : Attrs -> Reply) resident dirty cold high,
    option_map (fun r => read (snd r)) (select_inode resident dirty cold) =
    option_map (fun r => read (snd r))
      (option_map (extend_size high) (select_inode resident dirty cold)).
  Proof. intros. destruct (select_inode resident dirty cold); reflexivity. Qed.

  Theorem missing_record_produces_no_reply : forall (read : Attrs -> Reply),
    option_map (fun r => read (snd r)) (select_inode None None None) = None.
  Proof. reflexivity. Qed.
  (* Fixed-size stat fields do not include the inode's variable-length
     attributes. Calculate the visible size before applying the caller's
     block rule: logical blocks for engine_getattr, allocated for the VFS. *)
  Definition stat_reply (fixed : Attrs -> Reply) (blocks : nat -> nat)
                        (r : stored_inode) := (fixed (snd r), fst r, blocks (fst r)).

  Theorem borrowed_stat_matches_extended_record
      (fixed : Attrs -> Reply) blocks resident dirty cold high :
    option_map (fun r => let visible := Nat.max (fst r) high in
                         (fixed (snd r), visible, blocks visible))
      (select_inode resident dirty cold) =
    option_map (stat_reply fixed blocks)
      (option_map (extend_size high) (select_inode resident dirty cold)).
  Proof.
    destruct (select_inode resident dirty cold) as [[size fields]|]; [|reflexivity].
    unfold stat_reply, extend_size. simpl. now rewrite Nat.max_comm.
  Qed.

  Theorem sparse_stat_keeps_allocated_blocks (fixed : Attrs -> Reply)
      (r : stored_inode) high allocated :
    snd (stat_reply fixed (fun _ => allocated) (extend_size high r)) = allocated.
  Proof. reflexivity. Qed.
End AttributeProjection.

Print Assumptions project_attributes_before_size_adjustment.
Print Assumptions missing_record_produces_no_reply.
Print Assumptions borrowed_stat_matches_extended_record.
Print Assumptions sparse_stat_keeps_allocated_blocks.

(* Pool status samples ARC residency from attached engines only. For each
   gauge the contribution is a present count or capacity, not an eviction
   count or the remembered weight of a discarded inode. *)
Definition live_gauge (active : list nat) := fold_right Nat.add 0 active.

Theorem detach_drops_only_live_gauge : forall left right removed,
  live_gauge (left ++ removed :: right) = live_gauge (left ++ right) + removed.
Proof.
  unfold live_gauge. induction left; intros; simpl; [lia | rewrite IHleft; lia].
Qed.

Theorem selecting_another_engine_preserves_gauge : forall old next others,
  live_gauge (old :: next :: others) = live_gauge (next :: old :: others).
Proof. unfold live_gauge. intros. simpl. lia. Qed.

Print Assumptions detach_drops_only_live_gauge.
Print Assumptions selecting_another_engine_preserves_gauge.

(* The target is a preference, not additional admission credit. B1 and B2
   carry eviction weights; their allocation size never enters the target. *)
Definition recent_target (b1 : bool) (limit current remembered : nat) :=
  if b1 then Nat.min limit (current + remembered) else current - remembered.

Theorem history_moves_target_by_record_weight : forall limit current remembered,
  current <= limit ->
  recent_target true limit current remembered =
    current + Nat.min (limit - current) remembered /\
  recent_target false limit current remembered + Nat.min current remembered = current /\
  recent_target true limit current remembered <= limit.
Proof. unfold recent_target. intros. lia. Qed.

Definition prefer_frequent (recent target : nat) := recent <=? target.

Theorem planned_recent_victim_preserves_preference : forall xs inode e rest p,
  array_take inode xs = (Some e, rest) ->
  prefer_frequent (weight xs - snd e) p = prefer_frequent (weight rest) p.
Proof.
  intros. rewrite (unlink_subtracts_only_the_found_weight xs inode (Some e) rest H).
  now rewrite Nat.add_sub.
Qed.

Theorem history_can_protect_an_equal_recent_record : forall limit w,
  0 < w -> w <= limit ->
  prefer_frequent w 0 = false /\
  prefer_frequent w (recent_target true limit 0 w) = true /\
  prefer_frequent w (recent_target false limit w w) = false.
Proof.
  unfold prefer_frequent, recent_target. intros. repeat split;
    [apply Nat.leb_gt | apply Nat.leb_le | apply Nat.leb_gt]; lia.
Qed.

Print Assumptions history_moves_target_by_record_weight.
Print Assumptions planned_recent_victim_preserves_preference.
Print Assumptions history_can_protect_an_equal_recent_record.

(* Repeat demand may come from an earlier refusal or a ghost just consumed
   for this inode. Empty history must not bypass the first-refusal guard. *)
Definition forget_demand (inode : nat) (prior : list nat) :=
  filter (fun key => negb (Nat.eqb key inode)) prior.
Definition remember_demand inode prior :=
  inode :: firstn 3 (forget_demand inode prior).
Definition repeat_demand (inode : nat) (prior : list nat) (ghost : bool) :=
  ghost || existsb (Nat.eqb inode) prior.

Theorem exchange_requires_reuse : forall inode prior ghost clean victim incoming backing next,
  exchange_inode (repeat_demand inode prior ghost) clean victim incoming backing next = true ->
  (In inode prior \/ ghost = true) /\ clean = true /\ incoming + next <= victim + backing.
Proof.
  intros. unfold exchange_inode in H. repeat rewrite Bool.andb_true_iff in H.
  destruct H as [[[Reused Guard] _] Paid]. split.
  - unfold repeat_demand in Reused. apply Bool.orb_true_iff in Reused.
    destruct Reused as [Hit|Seen]; [now right|]. apply existsb_exists in Seen.
    destruct Seen as [key [Known Same]]. apply Nat.eqb_eq in Same. subst. now left.
  - now apply Nat.leb_le in Paid.
Qed.

Theorem four_demand_hints_bound key prior : length (remember_demand key prior) <= 4.
Proof. unfold remember_demand. rewrite length_cons, length_firstn. lia. Qed.

Theorem another_probe_preserves_demand a b prior :
  a <> b -> In a (remember_demand b (remember_demand a prior)).
Proof.
  intro Different. right. unfold remember_demand, forget_demand. simpl.
  apply Nat.eqb_neq in Different. rewrite Different. now left.
Qed.

Theorem invalidation_forgets_demand key prior : ~ In key (forget_demand key prior).
Proof. intro Hit. apply filter_In in Hit. rewrite Nat.eqb_refl in Hit. intuition discriminate. Qed.
Print Assumptions exchange_requires_reuse.
Print Assumptions four_demand_hints_bound.
Print Assumptions another_probe_preserves_demand.
Print Assumptions invalidation_forgets_demand.

(* Each attached engine supplies its total and its tracked recent weight.
   The target is a preference, excluded from both resident lanes. *)
Record balance_sample := {
  record_bytes : nat; recent_bytes : nat; target_bytes : nat
}.
Definition frequent_bytes (x : balance_sample) := record_bytes x - recent_bytes x.

Theorem lane_bytes_cover_live_records : forall engines,
  Forall (fun x => recent_bytes x <= record_bytes x) engines ->
  live_gauge (map recent_bytes engines) + live_gauge (map frequent_bytes engines) =
  live_gauge (map record_bytes engines).
Proof.
  intros engines H. induction H; [reflexivity|].
  unfold live_gauge in *. simpl. unfold frequent_bytes at 1. lia.
Qed.

(* Joining a separately sampled charge row uses its dataset key. A missing
   key must not fall back to the currently selected filesystem's target. *)
Definition dataset_balance (engines : nat -> option balance_sample) id x other :=
  if Nat.eqb id other then Some x else engines other.
Theorem other_dataset_keeps_its_own_balance : forall engines id x other,
  id <> other -> dataset_balance engines id x other = engines other.
Proof. intros. unfold dataset_balance. apply Nat.eqb_neq in H. now rewrite H. Qed.

Print Assumptions lane_bytes_cover_live_records.
Print Assumptions other_dataset_keeps_its_own_balance.

(* Count a pressure replacement only when a refused growth request ends
   in an insertion paid for by a local eviction. All counters saturate. *)
Definition covers_pressure (n refused inserted evicted : nat) :=
  n <= refused /\ n <= inserted /\ n <= evicted.

Theorem pressure_replacement_counts_once cap n r i e :
  covers_pressure n r i e ->
  covers_pressure (arc_add cap n 1) (arc_add cap r 1)
                  (arc_add cap i 1) (arc_add cap e 1).
Proof. unfold covers_pressure, arc_add. lia. Qed.

Theorem joined_pressure_remains_covered cap n r i e m s j f :
  covers_pressure n r i e -> covers_pressure m s j f ->
  covers_pressure (arc_add cap n m) (arc_add cap r s)
                  (arc_add cap i j) (arc_add cap e f).
Proof. unfold covers_pressure, arc_add. lia. Qed.
Print Assumptions pressure_replacement_counts_once.
Print Assumptions joined_pressure_remains_covered.

(* OPEN holds the engine across both reads. The ACL projection uses the
   stored record. The stat projection applies the visible size and the
   same allocated-block rule. No access decision survives the call. *)
Section OpenProjection.
  Context {Fields Attr Acl Caller : Type}.
  Variable fixed : Fields -> Attr.
  Variable acl : Fields -> option Acl.
  Variable check : Caller -> Attr * nat * nat -> option Acl -> bool.
  Definition separate_open caller high allocated (record : option (nat * Fields)) :=
    let access := option_map (fun r => acl (snd r)) record in
    let attr := option_map (stat_reply fixed (fun _ => allocated))
                  (option_map (extend_size high) record) in
    match attr, access with
    | Some a, Some x => Some (check caller a x)
    | _, _ => None
    end.
  Definition projected_open caller high allocated (record : option (nat * Fields)) :=
    option_map (fun r => check caller
      (fixed (snd r), Nat.max (fst r) high, allocated) (acl (snd r))) record.
  Theorem projected_open_matches_separate caller high allocated resident dirty cold :
    let record := select_inode resident dirty cold in
    projected_open caller high allocated record = separate_open caller high allocated record.
  Proof.
    cbv zeta. destruct (select_inode resident dirty cold) as [[size fields]|]; [|reflexivity].
    unfold projected_open, separate_open, extend_size, stat_reply. simpl. now rewrite Nat.max_comm.
  Qed.
  Theorem projected_open_denied caller high allocated size fields :
    check caller (fixed fields, Nat.max size high, allocated) (acl fields) = false ->
    projected_open caller high allocated (Some (size,fields)) = Some false.
  Proof. intro H. unfold projected_open. simpl. now rewrite H. Qed.
End OpenProjection.
Print Assumptions projected_open_matches_separate.
Print Assumptions projected_open_denied.

(* Refusal evidence belongs to a single inode. A lookup can use free
   credit but cannot spend a witness. Ghosts witness older residency. *)
Inductive refill_probe := Discover | Stat | Attribute.
Definition fixed_refill_ok probe seen_stat seen_attribute ghost :=
  match probe with
  | Discover => false
  | Stat => orb ghost seen_stat
  | Attribute => orb ghost seen_attribute
  end.

Theorem first_path_cannot_authorize_exchange :
  fixed_refill_ok Discover false false false = false /\
  fixed_refill_ok Stat false false false = false /\
  fixed_refill_ok Attribute true false false = false.
Proof. repeat split. Qed.

Theorem same_operation_or_ghost_authorizes_search :
  fixed_refill_ok Stat true false false = true /\
  fixed_refill_ok Attribute false true false = true /\
  fixed_refill_ok Attribute false false true = true.
Proof. repeat split. Qed.

Print Assumptions first_path_cannot_authorize_exchange.
Print Assumptions same_operation_or_ghost_authorizes_search.

(* One bucket has distinct exact keys. Replacement of a refused witness
   waits for its own operation or a previously evicted record. *)
Definition forget_refusal (id : nat) (bucket : list (nat * bool)) :=
  filter (fun e => negb (Nat.eqb id (fst e))) bucket.
Definition remember_refusal id witness bucket :=
  firstn 4 ((id, witness) :: forget_refusal id bucket).

Theorem one_refusal_bucket_is_bounded id witness bucket :
  length (remember_refusal id witness bucket) <= 4.
Proof. unfold remember_refusal. rewrite firstn_length. lia. Qed.

Theorem filling_one_inode_preserves_other_refusals id other witness bucket :
  id <> other -> In (other, witness) bucket ->
  In (other, witness) (forget_refusal id bucket).
Proof.
  intros Distinct Hit. apply filter_In. split; [exact Hit|].
  simpl. now apply negb_true_iff, Nat.eqb_neq.
Qed.

Theorem filling_one_inode_forgets_its_refusal id witness bucket :
  ~ In (id, witness) (forget_refusal id bucket).
Proof. unfold forget_refusal. intro H. apply filter_In in H. destruct H as [_ H].
  simpl in H. now rewrite Nat.eqb_refl in H.
Qed.

Print Assumptions one_refusal_bucket_is_bounded.
Print Assumptions filling_one_inode_preserves_other_refusals.
Print Assumptions filling_one_inode_forgets_its_refusal.

(* Only a committed fixed-pressure exchange places the new inode in T2. *)
Definition place_fixed_refill fixed exchanged (incoming : entry) (t1 t2 : lane) :=
  if andb fixed exchanged then (t1, incoming :: t2) else (incoming :: t1, t2).

Theorem confirmed_refill_joins_frequent_head_before_older_entries incoming t1 t2 :
  place_fixed_refill true true incoming t1 t2 = (t1, incoming :: t2).
Proof. reflexivity. Qed.

Theorem ordinary_admission_keeps_recent_placement fixed exchanged incoming t1 t2 :
  andb fixed exchanged = false ->
  place_fixed_refill fixed exchanged incoming t1 t2 = (incoming :: t1, t2).
Proof. intros H. unfold place_fixed_refill. now rewrite H. Qed.

Print Assumptions confirmed_refill_joins_frequent_head_before_older_entries.
Print Assumptions ordinary_admission_keeps_recent_placement.
