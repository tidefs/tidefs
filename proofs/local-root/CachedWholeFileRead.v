(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Generations are coupled to complete file bytes on fill. Every intervening
   file-data or size change contributes to the whole-inode generation, even
   when a sparse extending write lies beyond the requested range. *)
Record file_view := File { generation : nat; bytes : list nat }.

Definition range (data : list nat) offset size :=
  firstn size (skipn offset data).

Definition cache_reply (cached : file_view) current offset size :=
  if (current <=? generation cached) && (offset <=? length (bytes cached))
  then Some (range (bytes cached) offset size)
  else None.

Theorem current_complete_view_is_exact cached live offset size result :
  generation cached <= generation live ->
  (generation cached = generation live -> bytes cached = bytes live) ->
  cache_reply cached (generation live) offset size = Some result ->
  result = range (bytes live) offset size.
Proof.
  intros Order Agree. unfold cache_reply.
  destruct (_ && _) eqn:valid; [|discriminate].
  apply andb_true_iff in valid as [Current _]. apply Nat.leb_le in Current.
  intros Hit; inversion Hit. now rewrite (Agree ltac:(lia)).
Qed.

Theorem completed_mutation_refuses_previous_eof cached current offset size :
  generation cached < current ->
  cache_reply cached current offset size = None.
Proof.
  intros Older. unfold cache_reply.
  now rewrite (proj2 (Nat.leb_gt current (generation cached)) Older).
Qed.

Example valid_short_read :
  cache_reply (File 9 [1; 2; 3]) 9 1 4 = Some [2; 3].
Proof. reflexivity. Qed.

(* A distant write can turn old EOF into holes inside the bounded read. *)
Example sparse_extension_rejects_old_view :
  cache_reply (File 9 [1; 2; 3]) 10 0 4 = None /\
  range [1; 2; 3; 0; 0; 0; 4] 0 4 = [1; 2; 3; 0].
Proof. split; reflexivity. Qed.

Print Assumptions current_complete_view_is_exact.
Print Assumptions completed_mutation_refuses_previous_eof.

(* Backing table storage does not authorize a read or contribute a payload
   charge. Both tables can be replaced only after the resident set drains. *)
Definition release_drained_tables {Entry : Type}
    (resident : list Entry) (buckets queue : nat) :=
  match resident with
  | [] => (resident, (0, 0))
  | _ => (resident, (buckets, queue))
  end.

Theorem release_tables_preserves_resident_set {Entry} (rows : list Entry) buckets queue :
  fst (release_drained_tables rows buckets queue) = rows.
Proof. destruct rows; reflexivity. Qed.

Theorem drained_tables_hold_no_capacity {Entry} buckets queue :
  snd (release_drained_tables ([] : list Entry) buckets queue) = (0, 0).
Proof. reflexivity. Qed.

Print Assumptions release_tables_preserves_resident_set.
Print Assumptions drained_tables_hold_no_capacity.

(* Snapshot, ordinary, and rebuild-only owners each use the same exclusive
   slot for configured retention. Refusal neither changes the selected view
   nor promotes a rebuild-only owner to a writable namespace. *)
Definition reserve (limit occupied : nat) := occupied <? limit.
Definition mounted_payload (admitted : bool) (view : file_view) offset size :=
  if admitted then cache_reply view (generation view) offset size
  else Some (range (bytes view) offset size).

Theorem full_host_denies_retention_and_preserves_read limit occupied view offset size :
  limit <= occupied ->
  reserve limit occupied = false /\
  mounted_payload (reserve limit occupied) view offset size = Some (range (bytes view) offset size).
Proof. intros H. unfold mounted_payload, reserve. rewrite (proj2 (Nat.ltb_ge _ _) H). auto. Qed.

Theorem mounted_admission_stays_within_host_limit limit occupied :
  reserve limit occupied = true -> S occupied <= limit.
Proof. unfold reserve. now rewrite Nat.ltb_lt. Qed.

Print Assumptions full_host_denies_retention_and_preserves_read.
Print Assumptions mounted_admission_stays_within_host_limit.

(* Account the actual probe, not the request size or a later backing read.
   Bypassed requests never probe. Cap each statistic independently. *)
Definition hit_delta (reply : option (list nat)) :=
  match reply with Some data => (1, length data) | None => (0, 0) end.

Theorem served_bytes_are_current cached live offset size result :
  generation cached <= generation live ->
  (generation cached = generation live -> bytes cached = bytes live) ->
  cache_reply cached (generation live) offset size = Some result ->
  hit_delta (cache_reply cached (generation live) offset size) =
    (1, length (range (bytes live) offset size)).
Proof.
  intros Order Agree Hit. rewrite Hit.
  rewrite (current_complete_view_is_exact cached live offset size result Order Agree Hit).
  reflexivity.
Qed.

Theorem stale_probe_no_hit cached current offset size :
  generation cached < current ->
  hit_delta (cache_reply cached current offset size) = (0, 0).
Proof. intro H. now rewrite (completed_mutation_refuses_previous_eof _ _ _ _ H). Qed.

(* Under the mount registry lock each counter belongs either to a mounted
   adapter or to the joined total. Never publish a partial sum as a sample. *)
Definition pool_sample (cap retired : nat) (probes : list (option nat)) :=
  fold_left (fun total probe =>
    match total, probe with
    | Some a, Some b => Some (Nat.min cap (a + b))
    | _, _ => None
    end) probes (Some retired).

Theorem join_preserves_sample cap retired joined rest :
  pool_sample cap retired (Some joined :: rest) =
  pool_sample cap (Nat.min cap (retired + joined)) rest.
Proof. reflexivity. Qed.

Theorem incomplete_sample_unavailable cap retired probes :
  In None probes -> pool_sample cap retired probes = None.
Proof.
  unfold pool_sample. generalize (Some retired). induction probes as [|p ps IH];
    intros total Missing; [contradiction|].
  destruct Missing as [->|Missing]; simpl; [|now apply IH].
  destruct total; simpl; clear IH; induction ps; auto.
Qed.

Print Assumptions served_bytes_are_current.
Print Assumptions stale_probe_no_hit.
Print Assumptions join_preserves_sample.
Print Assumptions incomplete_sample_unavailable.

(* Partial payloads are not EOF witnesses. Only use a window when the
   entire request lies inside it, rebased to the original file offset. *)
Definition window_reply (window : file_view) current base offset size :=
  if (current <=? generation window) && (base <=? offset) &&
     (offset - base + size <=? length (bytes window))
  then Some (range (bytes window) (offset - base) size)
  else None.

Theorem current_window_is_exact live base span current offset size result :
  window_reply (File (generation live) (range (bytes live) base span))
    current base offset size = Some result ->
  current <= generation live /\ base <= offset /\
  length result = size /\ result = range (bytes live) offset size.
Proof.
  unfold window_reply, range. simpl. destruct (_ && _) eqn:ok; [|discriminate].
  repeat rewrite andb_true_iff in ok. repeat rewrite Nat.leb_le in ok.
  rewrite firstn_length in ok. intro Reply. inversion Reply; subst.
  split; [lia|]. split; [lia|]. split.
  - rewrite firstn_length, skipn_length, firstn_length. lia.
  - rewrite skipn_firstn_comm, skipn_skipn, firstn_firstn.
    rewrite Nat.min_l by lia. replace (offset - base + base) with offset by lia.
    reflexivity.
Qed.

(* A short read with EOF from the same observation holds the whole suffix.
   These bytes and its length stay coupled to the observed generation. *)
Definition tail_reply (tail : file_view) current base offset size :=
  if (current <=? generation tail) && (base <=? offset) &&
     (offset - base <=? length (bytes tail))
  then Some (range (bytes tail) (offset - base) size)
  else None.

Theorem current_tail_is_exact live base current offset size result :
  tail_reply (File (generation live) (skipn base (bytes live)))
    current base offset size = Some result ->
  current <= generation live /\ base <= offset /\
  result = range (bytes live) offset size.
Proof.
  unfold tail_reply, range; cbn.
  destruct (_ && _) eqn:ok; [|discriminate].
  repeat rewrite andb_true_iff in ok. repeat rewrite Nat.leb_le in ok.
  intros H; inversion H; subst. destruct ok as [[fresh ordered] _].
  split; [exact fresh|]. split; [exact ordered|].
  rewrite skipn_skipn. f_equal. f_equal. lia.
Qed.

Theorem old_tail_cannot_claim_eof tail base offset size current :
  generation tail < current -> tail_reply tail current base offset size = None.
Proof.
  intro H. assert (old : (current <=? generation tail) = false) by (apply Nat.leb_gt; lia).
  unfold tail_reply. now rewrite old.
Qed.
Print Assumptions current_tail_is_exact.
Print Assumptions old_tail_cannot_claim_eof.

(* A lower page gives EOF authority only if its end is the tail start. *)
Definition page_with_tail_reply (low : file_view) (suffix : list nat) base tail_base current offset size :=
  if base + length (bytes low) =? tail_base
  then tail_reply (File (generation low) (bytes low ++ suffix)) current base offset size
  else window_reply low current base offset size.

Theorem unjoined_lower_window_cannot_shorten low suffix base tail_base current offset size :
  base + length (bytes low) <> tail_base ->
  page_with_tail_reply low suffix base tail_base current offset size =
    window_reply low current base offset size.
Proof. intro H. unfold page_with_tail_reply. now rewrite (proj2 (Nat.eqb_neq _ _) H). Qed.
Print Assumptions unjoined_lower_window_cannot_shorten.

(* Replace only the full-page part of an existing pair. The tail and its
   EOF witness come from the same generation as the newly verified page. *)
Definition replace_before_tail old_gen new_gen base width tail_base (page tail : list nat) :=
  if (old_gen =? new_gen) && (length page =? width) && (base + width =? tail_base)
  then Some (File old_gen (page ++ tail)) else None.

Theorem replace_before_tail_keeps_charge_and_exact_suffix live base width offset size result :
  width <= length (skipn base (bytes live)) ->
  let suffix := skipn (base + width) (bytes live) in
  let page := range (bytes live) base width in
  exists joined,
    replace_before_tail (generation live) (generation live) base width (base + width) page suffix = Some joined /\
    length (bytes joined) = width + length suffix /\
    (tail_reply joined (generation live) base offset size = Some result ->
     result = range (bytes live) offset size).
Proof.
  intros Fits; cbn zeta. unfold range at 1.
  exists (File (generation live)
    (firstn width (skipn base (bytes live)) ++ skipn (base + width) (bytes live))).
  split.
  - unfold replace_before_tail. rewrite firstn_length, Nat.min_l by exact Fits.
    now rewrite !Nat.eqb_refl.
  - split.
    + cbn [bytes]. rewrite app_length, firstn_length. now rewrite Nat.min_l.
    + replace (skipn (base + width) (bytes live)) with (skipn width (skipn base (bytes live)))
        by (rewrite skipn_skipn; f_equal; lia).
      rewrite firstn_skipn. intros Reply.
      now apply current_tail_is_exact in Reply as [_ [_ Exact]].
Qed.

Theorem replace_before_tail_refuses_wrong_generation_or_gap old fresh base width tail_base page tail :
  old <> fresh \/ base + width <> tail_base ->
  replace_before_tail old fresh base width tail_base page tail = None.
Proof.
  unfold replace_before_tail.
  intros [Stale|Gap].
  - now rewrite (proj2 (Nat.eqb_neq _ _) Stale).
  - now rewrite (proj2 (Nat.eqb_neq _ _) Gap), andb_false_r.
Qed.

Print Assumptions replace_before_tail_keeps_charge_and_exact_suffix.
Print Assumptions replace_before_tail_refuses_wrong_generation_or_gap.

(* Two adjacent two-page windows. A same-generation refill straddles the
   preferred window's outer edge. The new span keeps that whole window. *)
Definition slide_pair (fresh adjacent preferred right : bool)
    (old : list (list nat)) (refill : list (list nat)) :=
  if fresh && adjacent && preferred then
    Some (if right then firstn 2 (skipn 1 old) ++ refill
          else refill ++ firstn 2 (skipn 1 old))
  else None.

Theorem slide_pair_keeps_verified_pages_and_charge right x a b c d :
  exists next,
    slide_pair true true true right (if right then [x; a; b; c] else [b; c; d; x])
        (if right then [c; d] else [a; b]) = Some next /\
    next = [a; b; c; d] /\
    length next = 4 /\
    firstn 2 (skipn 1 next) = [b; c].
Proof. destruct right; exists [a; b; c; d]; repeat split. Qed.

Theorem slide_pair_needs_fresh_adjacent_preference fresh adjacent preferred right old refill :
  fresh = false \/ adjacent = false \/ preferred = false ->
  slide_pair fresh adjacent preferred right old refill = None.
Proof. destruct fresh, adjacent, preferred; cbn; intuition discriminate. Qed.

Print Assumptions slide_pair_keeps_verified_pages_and_charge.
Print Assumptions slide_pair_needs_fresh_adjacent_preference.

Definition trim_shifted_pair (right two : bool) (pages : list (list nat)) :=
  firstn (if two then 2 else 3) (skipn (if right || two then 1 else 0) pages).

Theorem trim_shifted_pair_keeps_middle right two a b c d :
  let retained := trim_shifted_pair right two [a; b; c; d] in
  firstn 2 (skipn (if right || two then 0 else 1) retained) = [b; c] /\
  length retained + (if two then 2 else 1) = 4.
Proof. destruct right, two; split; reflexivity. Qed.

Definition shift_trim_charge ready funded old next : option nat :=
  if ready && funded && (next <=? old) then Some next else None.

Theorem shift_trim_does_not_spend_unfunded_credit ready funded budget charge :
  shift_trim_charge ready funded budget charge = Some charge ->
  ready = true /\ funded = true /\ charge <= budget.
Proof.
  unfold shift_trim_charge.
  destruct (ready && funded && (charge <=? budget)) eqn:E; try discriminate.
  intros _. apply andb_true_iff in E as [gates fits].
  apply andb_true_iff in gates as [R F].
  apply Nat.leb_le in fits.
  exact (conj R (conj F fits)).
Qed.

Print Assumptions trim_shifted_pair_keeps_middle.

Definition local_room_refusal (room width : nat) (fallback_refused : bool) :=
  (room <? width) && fallback_refused.

Theorem local_room_refusal_requires_shortage_and_refusal room width refused :
  local_room_refusal room width refused = true <-> room < width /\ refused = true.
Proof. unfold local_room_refusal. rewrite Bool.andb_true_iff, Nat.ltb_lt. reflexivity. Qed.

Print Assumptions local_room_refusal_requires_shortage_and_refusal.
Print Assumptions shift_trim_does_not_spend_unfunded_credit.

Theorem stale_or_crossing_window_misses window current base offset size :
  generation window < current \/ offset < base \/
  length (bytes window) < offset - base + size ->
  window_reply window current base offset size = None.
Proof.
  unfold window_reply. destruct (_ && _) eqn:ok; [|reflexivity].
  repeat rewrite andb_true_iff in ok. repeat rewrite Nat.leb_le in ok. lia.
Qed.

Print Assumptions current_window_is_exact.
Print Assumptions stale_or_crossing_window_misses.

(* The complete-file flag is separate from the page index: zero is also
   the base of a cached header. Reject an unrepresentable or rounded base. *)
Definition encode_window (unit limit offset : nat) :=
  let page := offset / unit in
  if (page <=? limit) && (page * unit =? offset)
  then Some page else None.
Theorem window_index_round_trips unit limit offset page :
  encode_window unit limit offset = Some page ->
  page <= limit /\ page * unit = offset.
Proof.
  unfold encode_window. destruct (_ && _) eqn:ok; [|discriminate].
  rewrite andb_true_iff, Nat.leb_le, Nat.eqb_eq in ok.
  intro Encoded. inversion Encoded. subst. tauto.
Qed.
Print Assumptions window_index_round_trips.

Inductive prefix_fill := Complete | Header | Bypass.
Definition classify_prefix (file_size got requested : nat) (reuse : bool) :=
  if (got =? file_size) && (got <=? requested) then Complete
  else if (got <? file_size) && (got =? requested) && reuse then Header
  else Bypass.

Theorem complete_requires_exact_eof file_size got requested reuse :
  classify_prefix file_size got requested reuse = Complete <->
  got = file_size /\ got <= requested.
Proof.
  unfold classify_prefix. destruct (_ && _) eqn:match_size;
  rewrite andb_true_iff, Nat.eqb_eq, Nat.leb_le in match_size ||
  rewrite andb_false_iff, Nat.eqb_neq, Nat.leb_gt in match_size.
  - tauto.
  - destruct (_ && _); split; [discriminate|lia|discriminate|lia].
Qed.

Theorem header_cannot_shorten_a_larger_read file_size requested got reuse current cached larger :
  classify_prefix file_size got requested reuse = Header ->
  length (bytes cached) = got -> requested < larger ->
  reuse = true /\ got < file_size /\ window_reply cached current 0 0 larger = None.
Proof.
  unfold classify_prefix. destruct (_ && _); [discriminate|].
  destruct (_ && _) eqn:ok; [|discriminate].
  repeat rewrite andb_true_iff in ok. rewrite Nat.ltb_lt, Nat.eqb_eq in ok.
  intros. split; [tauto|]. split; [lia|]. apply stale_or_crossing_window_misses. lia.
Qed.
Print Assumptions complete_requires_exact_eof.
Print Assumptions header_cannot_shorten_a_larger_read.

(* At status time the adapter classifies each resident copy once. This
   projection of payload lengths excludes the two retained tables. *)
Definition payload_row := (bool * nat)%type.
Definition payload_weight (rows : list payload_row) :=
  fold_right Nat.add 0 (map snd rows).
Definition payload_class (complete : bool) (rows : list payload_row) :=
  payload_weight (filter (fun row => Bool.eqb (fst row) complete) rows).

Theorem complete_and_window_bytes_partition_payload rows :
  payload_class true rows + payload_class false rows = payload_weight rows.
Proof.
  unfold payload_class, payload_weight. induction rows as [|[tag size] rest IH];
    [reflexivity|]. destruct tag; simpl; lia.
Qed.

(* Only the activity component of a departing mount can be retired. *)
Definition resident_sample (live : list nat) := fold_right Nat.add 0 live.
Theorem detach_releases_residency released left right :
  resident_sample (left ++ right) + released =
  resident_sample (left ++ released :: right).
Proof. unfold resident_sample. induction left; simpl; lia. Qed.
Print Assumptions complete_and_window_bytes_partition_payload.
Print Assumptions detach_releases_residency.

(* One hint per inode: generation, length, last body page (zero if
   absent), and whether the header missed. No data or admission credit. *)
Definition hint := (nat * nat * nat * bool)%type.
Definition window_key := (nat * hint)%type.
Definition without_inode (ino : nat) (h : list window_key) :=
  filter (fun k => negb (Nat.eqb ino (fst k))) h.
Definition remember_window (k : window_key) (h : list window_key) :=
  k :: firstn 3 (without_inode (fst k) h).
Definition window_repeat (k : window_key) (h : list window_key) := In k h.

Theorem four_window_hints_bound k h : length (remember_window k h) <= 4.
Proof. unfold remember_window. rewrite length_cons, length_firstn. lia. Qed.

Theorem new_hint_supersedes_same_inode ino now old h :
  window_repeat (ino, old) (remember_window (ino, now) h) -> old = now.
Proof.
  intros [Same | Past]; [now inversion Same|].
  assert (Member : In (ino, old) (without_inode ino h)).
  { rewrite <- (firstn_skipn 3 (without_inode ino h)). apply in_or_app. now left. }
  apply filter_In in Member. simpl in Member. rewrite Nat.eqb_refl in Member. intuition discriminate.
Qed.

Theorem another_file_preserves_repeat a b h :
  fst a <> fst b -> window_repeat a (remember_window b (remember_window a h)).
Proof.
  intro Different. right. unfold without_inode, remember_window. simpl.
  apply not_eq_sym, Nat.eqb_neq in Different. rewrite Different. now left.
Qed.

Theorem invalidation_forgets_repeat k h :
  ~ window_repeat k (without_inode (fst k) h).
Proof. intro Hit. apply filter_In in Hit. rewrite Nat.eqb_refl in Hit. intuition discriminate. Qed.
Print Assumptions four_window_hints_bound.
Print Assumptions new_hint_supersedes_same_inode.
Print Assumptions another_file_preserves_repeat.
Print Assumptions invalidation_forgets_repeat.

(* Window events form a subset of the existing per-Pool totals. Apply this
   componentwise to accepted/refused counts and the served/filled bytes. *)
Definition merge_counts (cap : nat) (a b : nat * nat) :=
  (Nat.min cap (fst a + fst b), Nat.min cap (snd a + snd b)).
Definition window_subset (counts : nat * nat) := snd counts <= fst counts.

Theorem window_subset_after_merge cap a b :
  window_subset a -> window_subset b -> window_subset (merge_counts cap a b).
Proof. unfold window_subset, merge_counts. simpl. lia. Qed.

Definition count_payload (cap : nat) (counts : nat * nat) amount (partial : bool) :=
  merge_counts cap counts (amount, if partial then amount else 0).

Theorem count_payload_preserves_subset cap counts amount partial :
  window_subset counts -> window_subset (count_payload cap counts amount partial).
Proof.
  intro Before. apply window_subset_after_merge; [assumption|].
  destruct partial; unfold window_subset; simpl; lia.
Qed.
Theorem complete_copy_is_not_a_window cap counts amount :
  fst counts <= cap -> window_subset counts ->
  snd (count_payload cap counts amount false) = snd counts.
Proof. unfold count_payload, merge_counts, window_subset. simpl. lia. Qed.
Print Assumptions window_subset_after_merge.
Print Assumptions count_payload_preserves_subset.
Print Assumptions complete_copy_is_not_a_window.

Definition remember_part (prior : hint) version span page : hint :=
  let '(v, n, body, header) := prior in
  let keep := (v =? version) && (n =? span) in
  if page =? 0 then (version, span, if keep then body else 0, true)
  else (version, span, page, keep && header).

Theorem alternate_header_and_body prior v n page : page <> 0 ->
  remember_part (remember_part prior v n 0) v n page = (v, n, page, true) /\
  remember_part (remember_part prior v n page) v n 0 = (v, n, page, true).
Proof.
  intro Nonzero. apply Nat.eqb_neq in Nonzero.
  destruct prior as [[[g l] b] h]. unfold remember_part.
  rewrite Nonzero. simpl. repeat rewrite Nat.eqb_refl. auto.
Qed.

(* Select a half by the original offset, not by indexing into the joined
   buffer. Both halves must have the same size and generation. *)
Definition pair_reply live span low body current offset size :=
  let base := if offset <? body then low else body in
  window_reply (File (generation live) (range (bytes live) base span))
    current base offset size.

Theorem paired_hit_is_exact live span low body current offset size result :
  pair_reply live span low body current offset size = Some result ->
  current <= generation live /\ length result = size /\
  result = range (bytes live) offset size /\
  ((low <= offset /\ offset + size <= low + span) \/
   (body <= offset /\ offset + size <= body + span)).
Proof.
  unfold pair_reply. intro Hit.
  pose proof (current_window_is_exact _ _ _ _ _ _ _ Hit) as Exact.
  unfold window_reply, range in Hit. simpl in Hit.
  destruct (_ && _) eqn:ok; [|discriminate].
  repeat rewrite andb_true_iff in ok. repeat rewrite Nat.leb_le in ok.
  rewrite length_firstn in ok. destruct (offset <? body); intuition lia.
Qed.

Theorem equal_halves_recover_each_window (head tail : list nat) :
  length head = length tail ->
  let half := length (head ++ tail) / 2 in
  firstn half (head ++ tail) = head /\ skipn half (head ++ tail) = tail.
Proof.
  intro Equal. rewrite length_app.
  replace (length head + length tail) with (length head * 2) by lia.
  rewrite Nat.div_mul by lia. cbv zeta.
  rewrite firstn_app, skipn_app, firstn_all, skipn_all, Nat.sub_diag. simpl.
  now rewrite app_nil_r.
Qed.
Print Assumptions alternate_header_and_body.
Print Assumptions paired_hit_is_exact.
Print Assumptions equal_halves_recover_each_window.

(* The high page index is exact. Zero in the distance field denotes
   the header, not two copies starting at the same offset. *)
Definition pair_distance limit low high :=
  if low =? 0 then Some 0
  else if high - low <=? limit then Some (high - low) else None.
Definition lower_page high distance := if distance =? 0 then 0 else high - distance.

Theorem pair_distance_round_trip limit low high distance :
  low < high -> pair_distance limit low high = Some distance ->
  distance <= limit /\ lower_page high distance = low.
Proof.
  unfold pair_distance, lower_page. intro Ascending.
  destruct (low =? 0) eqn:Header.
  - apply Nat.eqb_eq in Header. intro Same. inversion Same. simpl. lia.
  - destruct (high - low <=? limit) eqn:Fits; [|discriminate].
    apply Nat.leb_le in Fits. intro Same. inversion Same; subst.
    destruct (high - low =? 0) eqn:Gap; [apply Nat.eqb_eq in Gap|]; lia.
Qed.

(* The interior part of a hint remembers the most recent nonzero
   page and a distinct compatible predecessor, never a scan-only hit. *)
Definition remember_interior (newest previous page : nat) (compatible : bool) :=
  if newest =? page then (newest, previous)
  else (page, if compatible then newest else 0).
Theorem alternate_interior_pages a b previous :
  a <> b -> remember_interior a previous b true = (b, a) /\
            remember_interior b a a true = (a, b).
Proof.
  intro Distinct. unfold remember_interior.
  assert (Reverse : b <> a) by congruence.
  apply Nat.eqb_neq in Distinct. apply Nat.eqb_neq in Reverse.
  now rewrite Distinct, Reverse.
Qed.
Print Assumptions pair_distance_round_trip.
Print Assumptions alternate_interior_pages.

(* Reuse the two paid halves. A retained window can move to the other
   half when the incoming range crosses it. Both inputs are verified at
   the same generation before this operation. *)
Definition turn_pair (lower higher incoming : list nat) (keep_low new_low : bool) :=
  let kept := if keep_low then lower else higher in
  if new_low then incoming ++ kept else kept ++ incoming.

Theorem turnover_keeps_charge_and_bytes (lower higher incoming : list nat) (keep_low new_low : bool) :
  length lower = length higher -> length higher = length incoming ->
  let kept := if keep_low then lower else higher in
  let joined := turn_pair lower higher incoming keep_low new_low in
  length joined = length (lower ++ higher) /\
  firstn (length joined / 2) joined = (if new_low then incoming else kept) /\
  skipn (length joined / 2) joined = (if new_low then kept else incoming).
Proof.
  intros Equal Same. unfold turn_pair. destruct keep_low, new_low; cbv zeta.
  all: split; [repeat rewrite length_app; lia | apply equal_halves_recover_each_window; congruence].
Qed.
Print Assumptions turnover_keeps_charge_and_bytes.

(* File offsets must meet, not just the two halves in memory. *)
Lemma joined_adjacent_ranges data low span high :
  low + span = high ->
  range data low span ++ range data high span = range data low (span + span).
Proof.
  intro Meets. unfold range. subst high.
  replace (low + span) with (span + low) by lia. rewrite <- skipn_skipn.
  generalize (skipn low data) as tail. intro tail.
  rewrite <- (firstn_skipn span (firstn (span + span) tail)) at 1.
  rewrite firstn_firstn, skipn_firstn_comm. rewrite Nat.min_l by lia.
  now replace (span + span - span) with span by lia.
Qed.

Theorem adjacent_pair_hit_is_exact live low span high current offset size result :
  low + span = high ->
  window_reply (File (generation live)
    (range (bytes live) low span ++ range (bytes live) high span))
    current low offset size = Some result ->
  current <= generation live /\ low <= offset /\
  length result = size /\ result = range (bytes live) offset size.
Proof.
  intro Adjacent. rewrite joined_adjacent_ranges by exact Adjacent.
  apply current_window_is_exact.
Qed.
Print Assumptions joined_adjacent_ranges.
Print Assumptions adjacent_pair_hit_is_exact.

(* One table lookup yields a copy. A direct-I/O read must not become
   buffered because a later release makes its flags unavailable. *)
Record open_read := OpenRead { opened_inode : nat; engine_id : nat; direct_io : bool }.
Definition resolve_read (row : option open_read) inode (owner : nat) :=
  match row with
  | Some r => if opened_inode r =? inode
              then Some (engine_id r, owner, direct_io r) else None
  | None => None
  end.

Theorem one_read_handle_supplies_both row inode owner id applied direct :
  resolve_read row inode owner = Some (id, applied, direct) ->
  row = Some (OpenRead inode id direct) /\ applied = owner.
Proof.
  destruct row as [[ino fh flag]|]; simpl; [|discriminate].
  destruct (ino =? inode) eqn:Same; [|discriminate].
  apply Nat.eqb_eq in Same. intro Match. inversion Match. now subst.
Qed.

Theorem direct_read_cannot_resolve_as_buffered inode id owner id' owner' :
  resolve_read (Some (OpenRead inode id true)) inode owner <>
    Some (id', owner', false).
Proof. simpl. rewrite Nat.eqb_refl. discriminate. Qed.
Print Assumptions one_read_handle_supplies_both.
Print Assumptions direct_read_cannot_resolve_as_buffered.

(* An empty lookup or any pending extent needs the engine. A pending
   extent is not an unwritten reservation, even in a mixed range. *)
Inductive read_placement := FinalData | Reservation | PendingData.
Definition readable_on_volume (entry : read_placement) :=
  match entry with PendingData => false | _ => true end.
Definition placement_read (live : file_view) offset size (mapping : list read_placement)
    (mapped : list nat) :=
  match mapping with
  | [] => range (bytes live) offset size
  | _ => if forallb readable_on_volume mapping then mapped
         else range (bytes live) offset size
  end.

Theorem unplaced_read_preserves_data_and_eof live offset size mapping mapped :
  mapping = [] \/ In PendingData mapping ->
  let result := placement_read live offset size mapping mapped in
  result = range (bytes live) offset size /\
  length result = Nat.min size (length (bytes live) - offset).
Proof.
  intro Missing. unfold placement_read. destruct mapping as [|first rest].
  - simpl. split; [reflexivity|]. unfold range. now rewrite length_firstn, length_skipn.
  - destruct (forallb readable_on_volume (first :: rest)) eqn:All.
    + destruct Missing as [Bad|Pending]; [discriminate|].
      rewrite forallb_forall in All. specialize (All _ Pending). discriminate.
    + split; [reflexivity|]. unfold range. now rewrite length_firstn, length_skipn.
Qed.
Print Assumptions unplaced_read_preserves_data_and_eof.

(* The caller context is consumed by an engine read or by atime on a
   nonempty hit. Do not retain it in a payload entry. *)
Inductive read_path := Rejected | EngineRead | Hit (served : nat).
Definition needs_caller path (active : bool) :=
  match path with
  | Rejected => false
  | EngineRead => true
  | Hit n => negb (n =? 0) && active
  end.
Definition observed_caller path (active : bool) (ctx : option (list nat)) :=
  match path with
  | Rejected | Hit 0 => None
  | EngineRead => ctx
  | Hit (S _) => if active then ctx else None
  end.

Theorem deferred_caller_preserves_consumers path active caller :
  observed_caller path active (if needs_caller path active then Some caller else None) =
  observed_caller path active (Some caller).
Proof. destruct path as [| |[|n]], active; reflexivity. Qed.

Theorem passive_hit_needs_no_caller n : needs_caller (Hit n) false = false.
Proof. destruct n; reflexivity. Qed.
Print Assumptions deferred_caller_preserves_consumers.
Print Assumptions passive_hit_needs_no_caller.

(* FUSE request diagnostics are optional. The ordinary read histogram
   still consumes its start and finish samples on hits and misses. *)
Definition slow_report (enabled : bool) (start finish threshold : nat) :=
  if enabled && (threshold <=? finish - start) then Some (finish - start) else None.
Definition diagnostic_start (enabled : bool) (start : nat) :=
  if enabled then Some start else None.
Definition finish_guard (guard : option nat) finish threshold :=
  match guard with
  | Some start => slow_report true start finish threshold
  | None => None
  end.
Theorem optional_timer_preserves_report enabled start finish threshold :
  finish_guard (diagnostic_start enabled start) finish threshold =
  slow_report enabled start finish threshold.
Proof. destruct enabled; reflexivity. Qed.
Print Assumptions optional_timer_preserves_report.

(* The session splits its existing receive buffer at the number of bytes
   actually read. The parsed frame remains live. A fitting reply borrows
   only the overwritten prefix of the spare region, never the old tail. *)
Definition stage_hit (spare payload : list nat) :=
  if length payload <=? length spare
  then payload ++ skipn (length payload) spare
  else spare.
Definition send_hit (spare payload : list nat) :=
  if length payload <=? length spare
  then firstn (length payload) (stage_hit spare payload)
  else payload.

Theorem staged_hit_is_exact spare payload : send_hit spare payload = payload.
Proof.
  unfold send_hit, stage_hit. destruct (length payload <=? length spare); [|reflexivity].
  now rewrite firstn_app, firstn_all, Nat.sub_diag, firstn_O, app_nil_r.
Qed.

Theorem staging_preserves_frame_and_capacity (frame spare payload : list nat) :
  let buffer := frame ++ stage_hit spare payload in
  firstn (length frame) buffer = frame /\ length buffer = length (frame ++ spare).
Proof.
  simpl. split.
  - now rewrite firstn_app, firstn_all, Nat.sub_diag, firstn_O, app_nil_r.
  - unfold stage_hit. destruct (length payload <=? length spare) eqn:Fits; [|reflexivity].
    apply Nat.leb_le in Fits. repeat rewrite app_length. rewrite length_skipn. lia.
Qed.
Print Assumptions staged_hit_is_exact.
Print Assumptions staging_preserves_frame_and_capacity.

(* FUSE consumes the sender before attempting a reply. Even a failed
   transport send must not trigger a second attempt from the drop guard. *)
Inductive read_completion := SendData (payload : list nat) | SendError (code : nat) | Abandoned.
Definition attempt (pending : option nat) (completion : read_completion) :=
  match pending with
  | None => (None : option nat, [])
  | Some id => (None : option nat, [(id, match completion with
                                         | Abandoned => SendError 5
                                         | other => other
                                         end)])
  end.
Fixpoint read_attempts (pending : option nat) (events : list read_completion) :=
  match events with
  | [] => snd (attempt pending Abandoned)
  | event :: rest => let '(next, sent) := attempt pending event in
                     sent ++ read_attempts next rest
  end.
Lemma consumed_sender_stays_silent rest : read_attempts None rest = [].
Proof. induction rest; simpl; auto. Qed.
Theorem only_first_completion_is_attempted id event rest :
  read_attempts (Some id) (event :: rest) = snd (attempt (Some id) event).
Proof. simpl. now rewrite consumed_sender_stays_silent. Qed.
Theorem no_completion_attempts_eio id :
  read_attempts (Some id) [] = [(id, SendError 5)].
Proof. reflexivity. Qed.
Print Assumptions only_first_completion_is_attempted.
Print Assumptions no_completion_attempts_eio.

(* Outside writeback, an explicitly read-only local import keeps one
   immutable file view for the lifetime of the kernel mount. A new
   import starts without kernel pages from the preceding mount. *)
Definition keep_local_pages (fixed_local passive buffered reader : bool) :=
  fixed_local && passive && buffered && reader.
Definition reopen_read (keep : bool) (resident : option file_view)
    (live : file_view) offset size :=
  match resident with
  | Some page => if keep then range (bytes page) offset size
                 else range (bytes live) offset size
  | None => range (bytes live) offset size
  end.
Theorem local_reopen_preserves_bytes_and_eof fixed_local passive buffered reader
    resident live offset size :
  (fixed_local = true -> forall page, resident = Some page -> bytes page = bytes live) ->
  let result := reopen_read (keep_local_pages fixed_local passive buffered reader)
                            resident live offset size in
  result = range (bytes live) offset size /\
  length result = Nat.min size (length (bytes live) - offset).
Proof.
  intro Fixed. simpl. assert (Exact : reopen_read
    (keep_local_pages fixed_local passive buffered reader) resident live offset size =
    range (bytes live) offset size).
  { destruct resident as [page|]; [|reflexivity].
    destruct fixed_local; [|reflexivity]. simpl. rewrite (Fixed eq_refl page eq_refl).
    destruct (keep_local_pages true passive buffered reader); reflexivity. }
  rewrite Exact. split; [reflexivity|]. unfold range. now rewrite length_firstn, length_skipn.
Qed.
Theorem writable_import_reopens_without_kernel_reuse passive buffered reader :
  keep_local_pages false passive buffered reader = false.
Proof. reflexivity. Qed.
Print Assumptions local_reopen_preserves_bytes_and_eof.
Print Assumptions writable_import_reopens_without_kernel_reuse.

(* The local read-only mount fixes the positive name binding. The
   kernel's access time can differ, so use a separate zero attr TTL. *)
Definition fixed_lookup_ttls (fixed_local passive : bool) (profile : nat) :=
  (if fixed_local && passive then profile else 0, 0).
Definition observed_lookup (ttls : nat * nat) elapsed cached_id live_id cached_atime live_atime :=
  (if elapsed <? fst ttls then cached_id else live_id,
   if elapsed <? snd ttls then cached_atime else live_atime) : nat * nat.
Theorem fixed_lookup_keeps_identity_and_owner_time fixed_local passive profile elapsed
    cached_id live_id cached_atime live_atime :
  (fixed_local = true -> cached_id = live_id) ->
  observed_lookup (fixed_lookup_ttls fixed_local passive profile) elapsed
    cached_id live_id cached_atime live_atime = (live_id, live_atime).
Proof.
  intro Fixed. unfold observed_lookup, fixed_lookup_ttls.
  destruct fixed_local, passive; simpl; try reflexivity.
  rewrite (Fixed eq_refl). now destruct (elapsed <? profile).
Qed.
Print Assumptions fixed_lookup_keeps_identity_and_owner_time.

(* The fixed import stores the owner's reply, not the kernel's local time.
   The two TTLs govern different copies. Lack of credit bypasses reuse. *)
Definition owner_attr_ttl (fixed_local passive : bool) (profile wire : nat) :=
  if fixed_local && passive then profile else wire.
Definition fixed_attr_reply (funded passive : bool) (profile age saved live : nat) :=
  (if funded && (age <? owner_attr_ttl true passive profile 0) then saved else live, 0).
Theorem fixed_attr_matches_engine funded passive profile age saved live :
  saved = live -> fixed_attr_reply funded passive profile age saved live = (live, 0).
Proof. intro H. subst. unfold fixed_attr_reply. now destruct (funded && _). Qed.
Theorem fixed_attr_miss funded passive profile age saved live :
  (funded = false \/ passive = false \/ profile <= age) ->
  fixed_attr_reply funded passive profile age saved live = (live, 0).
Proof.
  unfold fixed_attr_reply, owner_attr_ttl. destruct funded, passive; simpl; try reflexivity.
  intros [H|[H|H]]; try discriminate. apply Nat.ltb_ge in H. now rewrite H.
Qed.
Theorem other_import_attr_ttl passive profile wire :
  owner_attr_ttl false passive profile wire = wire.
Proof. reflexivity. Qed.
Print Assumptions fixed_attr_matches_engine.
Print Assumptions fixed_attr_miss.
Print Assumptions other_import_attr_ttl.

(* A name alone cannot authorize an attribute hit. Only a GETATTR on
   the fixed local host mount derives a lifetime from both noatime
   policies. Export creates a new mount without the previous reply. *)
Definition host_attr_ttl (fixed owner_passive kernel_passive : bool) (profile : nat) :=
  if fixed && owner_passive && kernel_passive then profile else 0.
Definition stat_after_read fixed owner_passive kernel_passive profile age
    (same_mount : bool) (saved advanced live : nat) :=
  if same_mount && (age <? host_attr_ttl fixed owner_passive kernel_passive profile)
  then if kernel_passive then saved else advanced
  else live.
Theorem host_stat_preserves_owner_time fixed owner_passive kernel_passive profile age
    same_mount saved advanced live :
  (same_mount = true -> fixed = true -> owner_passive = true -> saved = live) ->
  stat_after_read fixed owner_passive kernel_passive profile age
    same_mount saved advanced live = live.
Proof.
  intro Stable. unfold stat_after_read, host_attr_ttl.
  destruct same_mount, fixed, owner_passive, kernel_passive; simpl; try reflexivity.
  destruct (age <? profile); auto.
Qed.
Theorem host_stat_expired_or_replaced fixed passive kernel profile age same saved moved live :
  (same = false \/ profile <= age) ->
  stat_after_read fixed passive kernel profile age same saved moved live = live.
Proof.
  unfold stat_after_read, host_attr_ttl.
  intros [->|H]; [reflexivity|].
  apply Nat.ltb_ge in H. destruct (_ && _ && _); simpl; try rewrite H;
    now rewrite andb_false_r.
Qed.
Print Assumptions host_stat_preserves_owner_time.
Print Assumptions host_stat_expired_or_replaced.

(* GETATTR reply probes use the same per-mount pool_sample fold as payloads.
   Expiry is a subset of misses. No probe on a disabled table. *)
Definition attr_probe (enabled : bool) (age : option nat) (ttl : nat) :=
  if enabled && (0 <? ttl) then
    match age with
    | Some a => if a <? ttl then (1, 0, 0) else (0, 1, 1)
    | None => (0, 1, 0)
    end
  else (0, 0, 0).
Theorem attr_probe_partition enabled age ttl :
  let '(h, m, e) := attr_probe enabled age ttl in
  h + m = (if enabled && (0 <? ttl) then 1 else 0) /\ e <= m.
Proof.
  unfold attr_probe. destruct (enabled && _); [destruct age as [a|]; [destruct (a <? ttl)|]|];
    simpl; lia.
Qed.
Theorem attr_expired_is_miss age ttl :
  0 < ttl -> ttl <= age -> attr_probe true (Some age) ttl = (0, 1, 1).
Proof.
  intros A B. apply Nat.ltb_lt in A. apply Nat.ltb_ge in B.
  unfold attr_probe. rewrite A, B. reflexivity.
Qed.
Theorem attr_incomplete_keeps_payload cap retired attrs payload :
  In None attrs ->
  (pool_sample cap retired attrs, pool_sample cap 0 payload) =
  (None, pool_sample cap 0 payload).
Proof. intro H. now rewrite (incomplete_sample_unavailable cap retired attrs H). Qed.
Print Assumptions attr_probe_partition.
Print Assumptions attr_expired_is_miss.
Print Assumptions attr_incomplete_keeps_payload.

(* Three interior windows at the same generation. Each gap is a nonzero
   byte, measured in 4 KiB units. The highest page stays in the slot. *)
Definition third_page_hint previous oldest :=
  if previous <=? oldest then oldest - previous else previous - oldest.
Theorem third_hint_exact previous oldest :
  (previous <= oldest -> previous + third_page_hint previous oldest = oldest) /\
  (oldest < previous -> previous - third_page_hint previous oldest = oldest).
Proof.
  unfold third_page_hint. destruct (previous <=? oldest) eqn:Order.
  - apply Nat.leb_le in Order. lia.
  - apply Nat.leb_gt in Order. lia.
Qed.
Theorem triple_gaps_round_trip a b c :
  a < b -> b < c -> b - a <= 255 -> c - b <= 255 ->
  let packed := (b - a) * 256 + (c - b) in
  packed < 256 * 256 /\ c - packed mod 256 = b /\
  c - packed mod 256 - packed / 256 = a.
Proof.
  intros AB BC Low High. cbn zeta.
  pose proof (Nat.div_mod ((b - a) * 256 + (c - b)) 256 ltac:(lia)).
  pose proof (Nat.mod_upper_bound ((b - a) * 256 + (c - b)) 256 ltac:(lia)). lia.
Qed.
Theorem packed_windows_keep_exact_bytes (a b c : list nat) n :
  length a = n -> length b = n -> length c = n ->
  let packed := a ++ b ++ c in
  length packed = 3 * n /\ firstn n packed = a /\
  firstn n (skipn n packed) = b /\ skipn n (skipn n packed) = c.
Proof.
  intros A B C. cbn zeta.
  rewrite firstn_app, skipn_app, <- A, firstn_all, skipn_all, Nat.sub_diag.
  rewrite firstn_O, skipn_O, app_nil_r, app_nil_l, A.
  rewrite firstn_app, skipn_app, <- B, firstn_all, skipn_all, Nat.sub_diag.
  rewrite firstn_O, skipn_O, app_nil_r, app_nil_l. repeat rewrite length_app. intuition lia.
Qed.
Theorem third_window_fits_only_with_credit used limit n :
  2 * n <= used -> n <= limit -> used <= limit - n ->
  used + n <= limit /\ 3 * n <= used + n.
Proof. lia. Qed.
Print Assumptions third_hint_exact.
Print Assumptions triple_gaps_round_trip.
Print Assumptions packed_windows_keep_exact_bytes.
Print Assumptions third_window_fits_only_with_credit.

(* One resident inode occupies one eviction slot. Whole files contribute
   no partial windows. Count layouts before combining the live mounts. *)
Inductive payload_layout := WholeCopy | SingleRange | TwoRanges | ThreeRanges.
Definition layout_width (l : payload_layout) :=
  match l with WholeCopy => 0 | SingleRange => 1 | TwoRanges => 2 | ThreeRanges => 3 end.
Definition layout_entries n (live : list payload_layout) :=
  length (filter (fun l => layout_width l =? n) live).
Theorem resident_entries_partition live :
  length live = layout_entries 0 live + layout_entries 1 live +
                layout_entries 2 live + layout_entries 3 live.
Proof.
  unfold layout_entries. induction live as [|l rest IH]; [reflexivity|].
  destruct l; simpl; lia.
Qed.
Theorem window_entries_recover_total live :
  resident_sample (map layout_width live) = layout_entries 1 live +
      2 * layout_entries 2 live + 3 * layout_entries 3 live.
Proof.
  unfold layout_entries, resident_sample. induction live as [|l rest IH]; [reflexivity|].
  destruct l; simpl; lia.
Qed.
Theorem include_live_window_entries n left right :
  layout_entries n (left ++ right) = layout_entries n left + layout_entries n right.
Proof. unfold layout_entries. now rewrite filter_app, length_app. Qed.
Print Assumptions resident_entries_partition.
Print Assumptions window_entries_recover_total.
Print Assumptions include_live_window_entries.

(* Slots in file order. Two distinct nonempty hits select the survivors;
   a fill puts the new range behind both of them. *)
Inductive third := LowSlot | MiddleSlot | HighSlot.
Definition promote_third (recent : third * third) (hit : third) :=
  match fst recent, hit with
  | LowSlot, LowSlot | MiddleSlot, MiddleSlot | HighSlot, HighSlot => recent
  | _, _ => (hit, fst recent)
  end.
Theorem two_hits_select_survivors recent a b :
  a <> b -> promote_third (promote_third recent a) b = (b, a).
Proof. destruct recent as [[] old], a, b; intro H; try contradiction; reflexivity. Qed.

Definition replace_third (incoming : third) (left right fresh : list nat) :=
  match incoming with
  | LowSlot => fresh ++ left ++ right
  | MiddleSlot => left ++ fresh ++ right
  | HighSlot => left ++ right ++ fresh
  end.
Theorem replace_third_preserves_survivors incoming left right fresh n :
  length left = n -> length right = n -> length fresh = n ->
  let packed := replace_third incoming left right fresh in
  let low := firstn n packed in
  let mid := firstn n (skipn n packed) in
  let high := skipn n (skipn n packed) in
  length packed = 3 * n /\
  match incoming with
  | LowSlot => (low, mid, high) = (fresh, left, right)
  | MiddleSlot => (low, mid, high) = (left, fresh, right)
  | HighSlot => (low, mid, high) = (left, right, fresh)
  end.
Proof.
  intros L R F. destruct incoming; cbn zeta; unfold replace_third.
  - pose proof (packed_windows_keep_exact_bytes fresh left right n F L R) as H.
    cbn zeta in H. destruct H as [N [A [B C]]]. now rewrite N, A, B, C.
  - pose proof (packed_windows_keep_exact_bytes left fresh right n L F R) as H.
    cbn zeta in H. destruct H as [N [A [B C]]]. now rewrite N, A, B, C.
  - pose proof (packed_windows_keep_exact_bytes left right fresh n L R F) as H.
    cbn zeta in H. destruct H as [N [A [B C]]]. now rewrite N, A, B, C.
Qed.
Print Assumptions two_hits_select_survivors.
Print Assumptions replace_third_preserves_survivors.

(* Demand only: remember the outgoing page of a paid triple. When a
   displaced page returns, replace its history position instead of
   dropping another one. Zero is not an interior page. *)
Definition displaced_pages (outgoing incoming : nat) (prior : list nat) :=
  firstn 8 (outgoing :: filter (fun p => negb (p =? incoming)) prior).
Theorem displaced_pages_bounded outgoing incoming prior :
  length (displaced_pages outgoing incoming prior) <= 8.
Proof. unfold displaced_pages. rewrite length_firstn. lia. Qed.
Theorem displacement_only_remembers_seen outgoing incoming prior p :
  In p (displaced_pages outgoing incoming prior) ->
  p = outgoing \/ (In p prior /\ p <> incoming).
Proof.
  unfold displaced_pages. intro Seen.
  assert (All : In p (outgoing :: filter (fun x => negb (x =? incoming)) prior)).
  { rewrite <- (firstn_skipn 8 (outgoing :: filter (fun x => negb (x =? incoming)) prior)).
    apply in_or_app. now left. }
  destruct All as [Same|Older]; [now left|right].
  apply filter_In in Older as [I N]. apply negb_true_iff, Nat.eqb_neq in N. auto.
Qed.
Theorem displaced_page_returns outgoing incoming prior :
  In outgoing (displaced_pages outgoing incoming prior).
Proof. unfold displaced_pages. simpl. auto. Qed.
Print Assumptions displaced_pages_bounded.
Print Assumptions displacement_only_remembers_seen.
Print Assumptions displaced_page_returns.

(* Distinguish probe evidence from filled copies. The first pair counts
   misses and history matches. The second counts window fills and actual
   displacements. A failed read can advance only the first pair. *)
Definition history_activity := ((nat * nat) * (nat * nat))%type.
Definition history_bounds (stats : history_activity) :=
  window_subset (fst stats) /\ window_subset (snd stats).
Definition probe_history cap (stats : history_activity) matched :=
  (count_payload cap (fst stats) 1 matched, snd stats).
Definition fill_history cap (stats : history_activity) displaced :=
  (fst stats, count_payload cap (snd stats) 1 displaced).
Theorem probe_history_only_counts_misses cap stats matched :
  history_bounds stats -> history_bounds (probe_history cap stats matched) /\
  snd (probe_history cap stats matched) = snd stats.
Proof.
  intros [M F]. split; [split; [apply count_payload_preserves_subset |] |]; auto.
Qed.
Theorem fill_history_only_counts_windows cap stats displaced :
  history_bounds stats -> history_bounds (fill_history cap stats displaced) /\
  fst (fill_history cap stats displaced) = fst stats.
Proof.
  intros [M F]. split; [split; [|apply count_payload_preserves_subset] |]; auto.
Qed.
Theorem merge_history_bounds cap a b :
  history_bounds a -> history_bounds b ->
  history_bounds (merge_counts cap (fst a) (fst b), merge_counts cap (snd a) (snd b)).
Proof. intros [MA FA] [MB FB]. split; apply window_subset_after_merge; assumption. Qed.
Print Assumptions probe_history_only_counts_misses.
Print Assumptions fill_history_only_counts_windows.
Print Assumptions merge_history_bounds.

(* A bitmap selects verified pages in increasing file order. Rank counts
   the present bits strictly below the requested page. A zero bit cannot
   be filled by the next packed page, even on a cross-page request. *)
Definition pack_pages (slots : list (option nat)) :=
  flat_map (fun slot => match slot with Some p => [p] | None => [] end) slots.
Definition packed_rank (slots : list (option nat)) :=
  length (filter (fun slot => match slot with Some _ => true | None => false end) slots).
Theorem packed_rank_exact slots : packed_rank slots = length (pack_pages slots).
Proof. unfold packed_rank, pack_pages. induction slots as [|[p|] rest IH]; simpl; congruence. Qed.
Fixpoint covered_run (slots : list (option nat)) : list nat :=
  match slots with Some p :: rest => p :: covered_run rest | _ => [] end.
Theorem packed_run_exact before after :
  firstn (length (covered_run after))
    (skipn (packed_rank before) (pack_pages (before ++ after))) = covered_run after.
Proof.
  rewrite packed_rank_exact. unfold pack_pages. rewrite flat_map_app, skipn_app,
    skipn_all, Nat.sub_diag. simpl.
  induction after as [|[p|] rest IH]; simpl; congruence.
Qed.
Theorem packed_page_insertion before after p :
  pack_pages (before ++ Some p :: after) =
  firstn (packed_rank before) (pack_pages (before ++ None :: after)) ++
  p :: skipn (packed_rank before) (pack_pages (before ++ None :: after)).
Proof.
  rewrite packed_rank_exact. unfold pack_pages. rewrite !flat_map_app.
  rewrite firstn_app, firstn_all, skipn_app, skipn_all, Nat.sub_diag.
  simpl. now rewrite app_nil_r.
Qed.
Definition clustered_charge n unit := n * unit + (if n <=? 3 then 0 else 8).
Theorem cluster_growth_charged n unit pool dataset :
  3 <= n -> n < 64 ->
  unit + (if n =? 3 then 8 else 0) <= Nat.min pool dataset ->
  let delta := clustered_charge (S n) unit - clustered_charge n unit in
  delta = unit + (if n =? 3 then 8 else 0) /\ delta <= pool /\ delta <= dataset.
Proof.
  unfold clustered_charge. intros A B.
  replace (S n <=? 3) with false by (symmetry; apply Nat.leb_gt; lia).
  replace (S n * unit) with (unit + n * unit) by reflexivity.
  destruct (Nat.eq_dec n 3) as [Eq|Ne].
  - rewrite (proj2 (Nat.leb_le n 3) (ltac:(lia))), (proj2 (Nat.eqb_eq n 3) Eq). cbn zeta. lia.
  - rewrite (proj2 (Nat.leb_gt n 3) (ltac:(lia))), (proj2 (Nat.eqb_neq n 3) Ne). cbn zeta. lia.
Qed.
Print Assumptions packed_rank_exact.
Print Assumptions packed_run_exact.
Print Assumptions packed_page_insertion.
Print Assumptions cluster_growth_charged.

(* Interpret the set bits in increasing absolute file-page order. Moving
   the base discards only positions outside the new span. A resident
   entry may move only if its population stays the same. *)
Definition span_base old page := Nat.min page (Nat.max old (page - 127)).
Definition span_bits base (pages : list nat) :=
  filter (fun p => (base <=? p) && (p <? base + 128)) pages.
Theorem span_includes_incoming old page :
  span_base old page <= page < span_base old page + 128.
Proof. unfold span_base. lia. Qed.
Theorem shifted_demand_exact old page pages :
  In page (span_bits (span_base old page) pages) <-> In page pages.
Proof.
  unfold span_bits. rewrite filter_In, Bool.andb_true_iff, Nat.leb_le, Nat.ltb_lt.
  pose proof (span_includes_incoming old page). intuition.
Qed.
Theorem packed_shift_preserves_order base pages :
  length (span_bits base pages) = length pages -> span_bits base pages = pages.
Proof.
  unfold span_bits. induction pages as [|p ps IH]; [reflexivity|].
  cbn [filter]. destruct ((base <=? p) && (p <? base + 128)) eqn:E.
  - simpl. intro H. f_equal. apply IH. lia.
  - pose proof (filter_length_le (fun q => (base <=? q) && (q <? base + 128)) ps).
    cbn [length]. lia.
Qed.
Theorem shifted_preference_exact base page :
  base <= page < base + 128 -> page - base < 128 /\ base + (page - base) = page.
Proof. lia. Qed.
Print Assumptions span_includes_incoming.
Print Assumptions shifted_demand_exact.
Print Assumptions packed_shift_preserves_order.
Print Assumptions shifted_preference_exact.

(* After shifting to the incoming span, the cold miss bitmap remembers
   distinct slots. A hit here is demand, not cached bytes. *)
Definition cold_probe (same : bool) (page : nat) (seen : list nat) :=
  if same then
    if in_dec Nat.eq_dec page seen then (true, seen) else (false, page :: seen)
  else (false, [page]).
Theorem cold_hit_requires_prior_miss same page seen :
  fst (cold_probe same page seen) = true <-> same = true /\ In page seen.
Proof.
  unfold cold_probe. destruct same; [destruct (in_dec Nat.eq_dec page seen)|];
    simpl; intuition congruence.
Qed.
Theorem cold_probe_bounded same page seen :
  page < 128 -> NoDup seen -> incl seen (seq 0 128) ->
  let after := snd (cold_probe same page seen) in
  NoDup after /\ incl after (seq 0 128) /\ length after <= 128.
Proof.
  intros H Distinct Slots after.
  assert (Fits : In page (seq 0 128)) by (apply in_seq; lia).
  assert (D : NoDup after).
  { unfold after, cold_probe. destruct same.
    - destruct (in_dec Nat.eq_dec page seen); cbn; auto using NoDup_cons.
    - cbn. repeat constructor. auto. }
  assert (I : incl after (seq 0 128)).
  { unfold after, cold_probe. destruct same.
    - destruct (in_dec Nat.eq_dec page seen); cbn [snd]; auto using incl_cons.
    - apply incl_cons; [exact Fits|]. intros x Hx. inversion Hx. }
  split; [exact D|]. split; [exact I|].
  pose proof (NoDup_incl_length D I) as Bound. now rewrite seq_length in Bound.
Qed.
Theorem cold_scan_no_invented_start same page seen q :
  In q (snd (cold_probe same page seen)) -> q = page \/ (same = true /\ In q seen).
Proof.
  unfold cold_probe. destruct same; [|simpl; intuition].
  destruct (in_dec Nat.eq_dec page seen); simpl; intuition.
Qed.
Print Assumptions cold_hit_requires_prior_miss.
Print Assumptions cold_probe_bounded.
Print Assumptions cold_scan_no_invented_start.

(* Cumulative nanoseconds from dispatch to the payload decision. An
   unprobed read has no outcome. The pair is (hit time, miss time). *)
Definition probe_time (cap : nat) (times : nat * nat) (outcome : option bool) (ns : nat) :=
  match outcome with
  | Some true => (Nat.min cap (fst times + ns), snd times)
  | Some false => (fst times, Nat.min cap (snd times + ns))
  | None => times
  end.
Theorem probe_time_exclusive cap times hit ns :
  let after := probe_time cap times (Some hit) ns in
  (if hit then snd after else fst after) = (if hit then snd times else fst times) /\
  (if hit then fst after else snd after) =
    Nat.min cap ((if hit then fst times else snd times) + ns).
Proof. destruct hit; split; reflexivity. Qed.
Theorem bypass_has_no_probe_time cap times ns : probe_time cap times None ns = times.
Proof. reflexivity. Qed.
Theorem probe_time_merge cap a b hit ns :
  merge_counts cap (probe_time cap a (Some hit) ns) b =
  probe_time cap (merge_counts cap a b) (Some hit) ns.
Proof. destruct hit; unfold merge_counts; simpl; f_equal; lia. Qed.
Print Assumptions probe_time_exclusive.
Print Assumptions bypass_has_no_probe_time.
Print Assumptions probe_time_merge.

(* The read timer owns one pending observation. A hit with no further
   work consumes it at the cache decision. Leaving the scope consumes
   any observation that is still pending. *)
Definition handler_stamp (ready : bool) (probe : nat) : list nat * bool :=
  if ready then ([probe], false) else ([], true).
Definition leave_handler (s : list nat * bool) (done : nat) :=
  fst s ++ if snd s then [done] else [].
Theorem one_handler_stamp ready probe done :
  leave_handler (handler_stamp ready probe) done = [if ready then probe else done].
Proof. destruct ready; reflexivity. Qed.
Theorem deferred_handler_stamp hit atime probe done :
  hit = false \/ atime = true ->
  leave_handler (handler_stamp (hit && negb atime) probe) done = [done].
Proof. intros H. rewrite one_handler_stamp. destruct hit, atime; intuition congruence. Qed.
Print Assumptions one_handler_stamp.
Print Assumptions deferred_handler_stamp.

(* One component of a status-time view. The Pool starts with the retired
   counters, while each dataset row starts empty and sees only live mounts. *)
Definition active_counter (cap key : nat) (mounts : list (nat * nat)) :=
  fold_left (fun total m =>
    if Nat.eqb key (fst m) then
      Some (Nat.min cap (match total with Some n => n | None => 0 end + snd m))
    else total) mounts None.
Theorem other_dataset_no_effect cap key other n mounts :
  key <> other -> active_counter cap key ((other,n) :: mounts) = active_counter cap key mounts.
Proof. intro H. unfold active_counter. simpl. apply Nat.eqb_neq in H.
  now rewrite H. Qed.
Theorem no_matching_mount_unavailable cap key mounts :
  Forall (fun m => key <> fst m) mounts -> active_counter cap key mounts = None.
Proof. intro H. induction H as [|[other n] rest Ne _ IH].
  - reflexivity.
  - rewrite other_dataset_no_effect; assumption. Qed.
Theorem active_remount_starts_fresh cap key n mounts :
  Forall (fun m => key <> fst m) mounts ->
  active_counter cap key (mounts ++ [(key,n)]) = Some (Nat.min cap n).
Proof. intros H. apply no_matching_mount_unavailable with (cap:=cap) in H.
  unfold active_counter in *. rewrite fold_left_app, H. simpl. now rewrite Nat.eqb_refl. Qed.
Print Assumptions other_dataset_no_effect.
Print Assumptions no_matching_mount_unavailable.
Print Assumptions active_remount_starts_fresh.

(* Local byte pressure. Credit for the entire fill is held already.
   The two retained slots are ordered by file page, not by popularity. *)
Definition trim_pair (a b : nat) := [Nat.min a b; Nat.max a b].
Theorem trim_keeps_exactly_preferred a b p :
  In p (trim_pair a b) <-> p = a \/ p = b.
Proof. unfold trim_pair. simpl. lia. Qed.
Theorem trim_pair_ordered a b :
  a <> b -> Nat.min a b < Nat.max a b.
Proof. lia. Qed.
Theorem trim_refill_funded used limit cluster pair payload tables :
  used <= limit -> cluster <= used -> pair <= cluster ->
  payload + tables <= cluster - pair -> cluster - pair <= 2 * payload ->
  let after := used - cluster + pair + payload + tables in
  after <= used /\ after <= limit /\
  used - after = cluster - pair - (payload + tables) /\
  used - after <= payload.
Proof. cbn zeta. lia. Qed.
Print Assumptions trim_keeps_exactly_preferred.
Print Assumptions trim_pair_ordered.
Print Assumptions trim_refill_funded.

(* Page zero is a valid displaced offset. Unused slots contain zero too,
   so consult exactly the occupied prefix and never infer EOF from it. *)
Definition stored_history (live : list nat) := live ++ repeat 0 (8 - length live).
Theorem occupied_history_exact live p :
  In p (firstn (length live) (stored_history live)) <-> In p live.
Proof.
  unfold stored_history. rewrite firstn_app, Nat.sub_diag, firstn_all. simpl.
  now rewrite app_nil_r.
Qed.
Theorem displaced_header_visible incoming prior :
  let live := displaced_pages 0 incoming prior in
  In 0 (firstn (length live) (stored_history live)).
Proof. cbn zeta. apply occupied_history_exact. apply displaced_page_returns. Qed.
Theorem header_triple_gap_exact middle high :
  0 < middle -> middle < high -> middle <= 255 -> high - middle <= 255 ->
  let gaps := middle * 256 + (high - middle) in
  high - gaps mod 256 = middle /\ high - gaps mod 256 - gaps / 256 = 0.
Proof.
  intros A B C D. pose proof (triple_gaps_round_trip 0 middle high A B ltac:(lia) D) as H.
  cbn zeta in H. rewrite Nat.sub_0_r in H. exact (proj2 H).
Qed.
Theorem packed_prefix_not_eof cached current requested :
  length (bytes cached) < requested -> window_reply cached current 0 0 requested = None.
Proof. intro H. apply stale_or_crossing_window_misses. lia. Qed.
Print Assumptions occupied_history_exact.
Print Assumptions displaced_header_visible.
Print Assumptions header_triple_gap_exact.
Print Assumptions packed_prefix_not_eof.

(* The tail is empty for a triple, then eight or sixteen bytes. An
   in-place replacement may never spend credit on a longer bitmap. *)
Definition paid_tail old (wide : bool) := Nat.max old (if wide then 16 else 8).
Theorem packed_tail_funded n unit old wide pool dataset :
  (old = 0 \/ old = 8 \/ old = 16) ->
  unit + (paid_tail old wide - old) <= Nat.min pool dataset ->
  let delta := S n * unit + paid_tail old wide - (n * unit + old) in
  delta = unit + (paid_tail old wide - old) /\ delta <= pool /\ delta <= dataset.
Proof. cbn zeta. unfold paid_tail. rewrite Nat.mul_succ_l. destruct wide; lia. Qed.
Theorem packed_tail_no_unpaid_widen old :
  paid_tail old true = old -> 16 <= old.
Proof. unfold paid_tail. lia. Qed.
Theorem packed_tail_recovered n unit tail :
  tail < unit -> (n * unit + tail) mod unit = tail.
Proof.
  intro H. rewrite Nat.add_comm, Nat.mod_add by lia. now apply Nat.mod_small.
Qed.
Theorem packed_insert_preserves_prefix (left right added tail : list nat) :
  firstn (length left) (left ++ added ++ right ++ tail) = left /\
  skipn (length left + length added) (left ++ added ++ right ++ tail) = right ++ tail.
Proof.
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. rewrite app_nil_r.
  rewrite skipn_app, skipn_all2 by lia. replace (length left + length added - length left)
    with (length added) by lia. rewrite skipn_app, skipn_all, Nat.sub_diag. auto.
Qed.
Print Assumptions packed_tail_funded.
Print Assumptions packed_tail_no_unpaid_widen.
Print Assumptions packed_tail_recovered.
Print Assumptions packed_insert_preserves_prefix.

(* An aligned batch is one window. The absolute base and pair distances
   remain in 4 KiB pages. The bitmap indexes whole batches. *)
Definition batch_index (stride page : nat) :=
  if (0 <? stride) && (page mod stride =? 0) then Some (page / stride) else None.
Theorem aligned_batch_exact stride page slot :
  batch_index stride page = Some slot -> 0 < stride /\ slot * stride = page.
Proof.
  unfold batch_index. destruct (_ && _) eqn:E; [|discriminate].
  rewrite andb_true_iff, Nat.ltb_lt, Nat.eqb_eq in E. intros H. inversion H. subst.
  destruct E as [S R]. split; [exact S|].
  pose proof (Nat.div_mod page stride ltac:(lia)) as D. rewrite R, Nat.add_0_r in D.
  now rewrite Nat.mul_comm.
Qed.
Theorem batch_width_exact count unit tail :
  0 < count -> (count * unit + tail - tail) / count = unit.
Proof. intro H. rewrite Nat.add_sub, Nat.mul_comm. apply Nat.div_mul. lia. Qed.
Theorem batch_trim_offsets base stride low high :
  low < high -> 0 < stride ->
  (base + high * stride) - (high - low) * stride = base + low * stride.
Proof. intros. rewrite Nat.mul_sub_distr_r. nia. Qed.
Theorem batch_growth_fits n unit cap :
  0 < unit -> S n * unit <= cap -> n * unit < cap /\ S n <= cap / unit.
Proof.
  intros U Fits. split; [rewrite Nat.mul_succ_l in Fits; lia|].
  apply Nat.div_le_lower_bound; [lia|]. now rewrite Nat.mul_comm.
Qed.
Print Assumptions aligned_batch_exact.
Print Assumptions batch_width_exact.
Print Assumptions batch_trim_offsets.
Print Assumptions batch_growth_fits.

(* Payload bytes exclude bitmap storage. Whole files contribute zero
   windows, and each other entry has a common retained window width. *)
Definition large_window_sample threshold count payload :=
  if (0 <? count) && (threshold * count <? payload)
  then (count, payload) else (0, 0).
Theorem large_window_width_exact threshold count width :
  0 < count ->
  large_window_sample threshold count (width * count) =
    if threshold <? width then (count, width * count) else (0, 0).
Proof.
  intro C. unfold large_window_sample. rewrite (proj2 (Nat.ltb_lt 0 count) C).
  destruct (threshold <? width) eqn:E.
  - apply Nat.ltb_lt in E. assert (L : threshold * count < width * count) by nia.
    apply Nat.ltb_lt in L. now rewrite L.
  - apply Nat.ltb_ge in E. assert (L : width * count <= threshold * count) by nia.
    apply Nat.ltb_ge in L. now rewrite L.
Qed.
Theorem large_window_excludes_whole threshold bytes :
  large_window_sample threshold 0 bytes = (0, 0).
Proof. reflexivity. Qed.
Theorem large_window_subset threshold count payload :
  let '(n, b) := large_window_sample threshold count payload in
  n <= count /\ b <= payload.
Proof. unfold large_window_sample. destruct (_ && _); lia. Qed.
Print Assumptions large_window_width_exact.
Print Assumptions large_window_excludes_whole.
Print Assumptions large_window_subset.

(* One-page prefix and larger body. Evidence cannot cross generations. *)
Definition page_observed old_version version observed :=
  (old_version =? version) && observed.
Theorem retained_header_current old_version version observed :
  page_observed old_version version observed = true <->
    old_version = version /\ observed = true.
Proof. unfold page_observed. now rewrite andb_true_iff, Nat.eqb_eq. Qed.

Definition mixed_reply live prefix body width current offset size :=
  let '(base, span) := if offset <? body then
    (0, if prefix =? body then prefix + width else prefix)
    else (body, width) in
  window_reply (File (generation live) (range (bytes live) base span))
    current base offset size.
Theorem mixed_hit_exact live prefix body width current offset size result :
  mixed_reply live prefix body width current offset size = Some result ->
  current <= generation live /\ length result = size /\
  result = range (bytes live) offset size /\
  (offset + size <= prefix \/ (body <= offset /\ offset + size <= body + width) \/
     (prefix = body /\ offset + size <= prefix + width)).
Proof.
  unfold mixed_reply. destruct (offset <? body); intro Hit;
  pose proof (current_window_is_exact _ _ _ _ _ _ _ Hit) as Exact;
  unfold window_reply, range in Hit; simpl in Hit;
  destruct (_ && _) eqn:ok; try discriminate;
  repeat rewrite andb_true_iff in ok; repeat rewrite Nat.leb_le in ok;
  rewrite length_firstn in ok.
  - destruct (prefix =? body) eqn:E; [apply Nat.eqb_eq in E|]; intuition lia.
  - intuition lia.
Qed.
Theorem mixed_split_exact (head tail : list nat) prefix : length head = prefix ->
  firstn prefix (head ++ tail) = head /\ skipn prefix (head ++ tail) = tail.
Proof.
  intros <-. rewrite firstn_app, skipn_app, Nat.sub_diag, firstn_all, skipn_all.
  simpl. now rewrite app_nil_r.
Qed.
Theorem mixed_large_sample prefix width : prefix < width ->
  large_window_sample prefix 1 (prefix + width - prefix) = (1, width).
Proof. intro W. replace (prefix + width - prefix) with width by lia.
  unfold large_window_sample. rewrite Nat.mul_1_r. apply Nat.ltb_lt in W. now rewrite W.
Qed.
Print Assumptions retained_header_current.
Print Assumptions mixed_hit_exact.
Print Assumptions mixed_split_exact.
Print Assumptions mixed_large_sample.

(* One page precedes all body slots and is not represented by a bit. *)
Theorem header_cluster_gap prefix width index :
  prefix < width -> 0 < index -> prefix < index * width.
Proof. intros. nia. Qed.
Theorem header_cluster_width prefix count width tail :
  0 < count ->
  (prefix + count * width + tail - tail - prefix) / count = width.
Proof.
  intro C. replace (prefix + count * width + tail - tail - prefix) with (width * count) by nia.
  apply Nat.div_mul. lia.
Qed.
Theorem header_cluster_rank (header payload : list nat) at_byte len :
  range (header ++ payload) (length header + at_byte) len = range payload at_byte len.
Proof.
  unfold range. rewrite Nat.add_comm, <- skipn_skipn, skipn_app, skipn_all, Nat.sub_diag.
  reflexivity.
Qed.
Theorem header_cluster_trim prefix count width bitmap :
  0 < count ->
  prefix + count * width + bitmap - (prefix + width) = (count - 1) * width + bitmap.
Proof. intros. nia. Qed.
Theorem header_cluster_large prefix count width :
  prefix < width -> 0 < count ->
  large_window_sample prefix (S count - 1) (prefix + count * width - prefix) =
  (count, count * width).
Proof.
  intros W C. replace (S count - 1) with count by lia.
  replace (prefix + count * width - prefix) with (width * count) by nia.
  rewrite large_window_width_exact by exact C. apply Nat.ltb_lt in W.
  now rewrite W, Nat.mul_comm.
Qed.
Print Assumptions header_cluster_gap.
Print Assumptions header_cluster_width.
Print Assumptions header_cluster_rank.
Print Assumptions header_cluster_trim.
Print Assumptions header_cluster_large.

(* Each ordinary reply owns its own request id. Sending, including a
   failed transport attempt, cannot consume the next reply's target. *)
Definition reopen_attempts first second one two :=
  read_attempts (Some first) one ++ read_attempts (Some second) two.
Theorem reopen_targets_independent first second one two :
  map fst (reopen_attempts first second one two) = [first; second].
Proof.
  unfold reopen_attempts. destruct one, two; simpl;
    repeat rewrite consumed_sender_stays_silent; reflexivity.
Qed.
Theorem failed_reopen_no_retry first second event rest :
  reopen_attempts first second (event :: rest) [] =
  snd (attempt (Some first) event) ++ [(second, SendError 5)].
Proof. unfold reopen_attempts. simpl. now rewrite consumed_sender_stays_silent. Qed.
Print Assumptions reopen_targets_independent.
Print Assumptions failed_reopen_no_retry.

(* One residency gauge over the live mounts. Unlike cumulative activity,
   its total begins at zero and the charged bytes bound the sum. *)
Fixpoint live_gauge (select : nat -> bool) (mounts : list (nat * nat)) :=
  match mounts with
  | [] => 0
  | (key,n) :: rest => (if select key then n else 0) + live_gauge select rest
  end.
Theorem dataset_gauge_partition key mounts :
  live_gauge (fun _ => true) mounts =
  live_gauge (Nat.eqb key) mounts + live_gauge (fun k => negb (key =? k)) mounts.
Proof.
  induction mounts as [|[k n] rest IH]; simpl; [reflexivity|].
  destruct (key =? k); simpl; lia.
Qed.
Theorem dataset_gauge_detach key k n mounts :
  live_gauge (Nat.eqb key) ((k,n) :: mounts) - live_gauge (Nat.eqb key) mounts =
  (if key =? k then n else 0).
Proof. simpl. lia. Qed.
Theorem dataset_gauge_subset key mounts :
  live_gauge (Nat.eqb key) mounts <= live_gauge (fun _ => true) mounts.
Proof. rewrite (dataset_gauge_partition key). lia. Qed.
Print Assumptions dataset_gauge_partition.
Print Assumptions dataset_gauge_detach.
Print Assumptions dataset_gauge_subset.

(* Project a summary onto its inode, generation and one window observation.
   A shared index never substitutes for the full key. Read before replacing
   the slot so that even a five-file rotation through one index can warm. *)
Definition summary_slot (ino : nat) := ino mod 8.
Definition restore_summary ino version (entry : option window_key) :=
  match entry with
  | Some (key, (((v,n),page),head)) =>
      if (key =? ino) && (v =? version) then Some (v,n,page,head) else None
  | None => None
  end.
Theorem summary_match_exact ino version entry h :
  restore_summary ino version entry = Some h ->
  entry = Some (ino,h) /\ fst (fst (fst h)) = version.
Proof.
  destruct entry as [[key [[[v n] page] head]]|]; simpl; [|discriminate].
  destruct ((_ =? _) && (_ =? _)) eqn:E; [|discriminate].
  rewrite andb_true_iff, !Nat.eqb_eq in E. intro H. inversion H. simpl. now destruct E; subst.
Qed.
Definition swap_summary ino version outgoing entry :=
  (restore_summary ino version entry, Some (outgoing : window_key)).
Theorem summary_return_before_displacement ino v n page head outgoing :
  let h := (v,n,page,head) in
  swap_summary ino v outgoing (Some (ino,h)) = (Some h, Some outgoing).
Proof. simpl. unfold swap_summary. simpl. now rewrite !Nat.eqb_refl. Qed.
Theorem summary_collision_cannot_match ino v other h :
  ino <> other -> summary_slot ino = summary_slot other ->
  restore_summary ino v (Some (other,h)) = None.
Proof.
  intros Ne _. destruct h as [[[g n] p] b]. simpl.
  assert (other =? ino = false) as E by (apply Nat.eqb_neq; congruence).
  now rewrite E.
Qed.
Theorem summary_slots_bounded ino : summary_slot ino < 8.
Proof. apply Nat.mod_upper_bound. lia. Qed.
Print Assumptions summary_match_exact.
Print Assumptions summary_return_before_displacement.
Print Assumptions summary_collision_cannot_match.
Print Assumptions summary_slots_bounded.

(* First vacancy wins. Only a full table uses the inode index. *)
Fixpoint vacant_summary (slots : list (option window_key)) : option nat :=
  match slots with
  | [] => None
  | None :: _ => Some 0
  | Some _ :: rest => option_map S (vacant_summary rest)
  end.
Theorem vacancy_is_empty slots index :
  vacant_summary slots = Some index -> nth_error slots index = Some None.
Proof.
  revert index. induction slots as [|[k|] rest IH]; simpl; intros index Found;
    try discriminate.
  - destruct (vacant_summary rest) eqn:E; simpl in Found; [|discriminate].
    inversion Found. simpl. now apply IH.
  - now inversion Found.
Qed.
Theorem fallback_only_when_full slots :
  vacant_summary slots = None -> ~ In None slots.
Proof.
  induction slots as [|[k|] rest IH]; simpl; intro H; try discriminate; try tauto.
  destruct (vacant_summary rest); simpl in H; [discriminate|]. intuition discriminate.
Qed.
Print Assumptions vacancy_is_empty.
Print Assumptions fallback_only_when_full.

(* A departing history can share a slot only with the same observations.
   Split the inode into its aligned group and a bit in that group. *)
Definition summary_member block mask ino :=
  (block =? ino / 32) && Nat.testbit mask (ino mod 32).
Theorem summary_split_exact i j :
  i / 32 = j / 32 -> i mod 32 = j mod 32 -> i = j.
Proof.
  intros H E. pose proof (Nat.div_mod i 32 ltac:(lia)).
  pose proof (Nat.div_mod j 32 ltac:(lia)). lia.
Qed.
Theorem summary_bit_fits i : i mod 32 < 32.
Proof. apply Nat.mod_upper_bound. lia. Qed.
Theorem summary_insert_exact i mask :
  summary_member (i / 32) (Nat.setbit mask (i mod 32)) i = true.
Proof. unfold summary_member. now rewrite Nat.eqb_refl, Nat.setbit_eq. Qed.
Theorem summary_remove_exact i mask :
  summary_member (i / 32) (Nat.clearbit mask (i mod 32)) i = false.
Proof. unfold summary_member. now rewrite Nat.eqb_refl, Nat.clearbit_eq. Qed.
Theorem summary_sibling_unchanged i j mask : i <> j ->
  let member := fun m => summary_member (i / 32) m j in
  member (Nat.setbit mask (i mod 32)) = member mask /\
  member (Nat.clearbit mask (i mod 32)) = member mask.
Proof.
  intro D. unfold summary_member. cbv zeta.
  destruct (i / 32 =? j / 32) eqn:E; [|split; reflexivity].
  apply Nat.eqb_eq in E.
  assert (i mod 32 <> j mod 32) by (intro H; apply D; now apply summary_split_exact).
  rewrite Nat.setbit_neq, Nat.clearbit_neq by congruence. now split.
Qed.
(* Full and compatible describe the table after taking a member. *)
Definition summary_events (taken matched save full compatible : bool) :=
  (taken && matched, save && full && negb compatible).
Theorem summary_repeats_require_match taken matched save full compatible :
  fst (summary_events taken matched save full compatible) = true ->
  taken = true /\ matched = true.
Proof. apply andb_true_iff. Qed.
Theorem summary_replacement_requires_full taken matched save full compatible :
  snd (summary_events taken matched save full compatible) = true ->
  compatible = false /\ save = true /\ full = true.
Proof. destruct compatible, save, full; simpl; intuition discriminate. Qed.
Theorem summary_activity_merge cap m n a b :
  a <= m -> b <= n -> Nat.min cap (a + b) <= Nat.min cap (m + n).
Proof. lia. Qed.
Print Assumptions summary_split_exact.
Print Assumptions summary_bit_fits.
Print Assumptions summary_insert_exact.
Print Assumptions summary_remove_exact.
Print Assumptions summary_sibling_unchanged.
Print Assumptions summary_repeats_require_match.
Print Assumptions summary_replacement_requires_full.
Print Assumptions summary_activity_merge.

(* An ungrouped slot represents one file. Each group contributes its
   population count, from one to 32. Retired mounts have no slots. *)
Definition summary_slots (counts : list nat) :=
  length (filter (fun n => negb (n =? 0)) counts).
Definition summarized_files (counts : list nat) := fold_right Nat.add 0 counts.
Theorem live_summary_bounds counts :
  Forall (fun n => n <= 32) counts ->
  summary_slots counts <= length counts /\
  summary_slots counts <= summarized_files counts /\
  summarized_files counts <= 32 * summary_slots counts.
Proof.
  unfold summary_slots, summarized_files. intro H.
  induction H as [|[|n] rest B _ IH]; simpl; lia.
Qed.
Theorem live_summary_join left right :
  summary_slots (left ++ right) = summary_slots left + summary_slots right /\
  summarized_files (left ++ right) = summarized_files left + summarized_files right.
Proof.
  unfold summary_slots, summarized_files. rewrite filter_app, length_app. split; [reflexivity|].
  induction left; simpl; lia.
Qed.
Theorem last_summary_member_releases_slot n rest :
  summary_slots (S n :: rest) - summary_slots (n :: rest) = if n =? 0 then 1 else 0.
Proof.
  destruct n.
  - change (S (summary_slots rest) - summary_slots rest = 1). lia.
  - change (S (summary_slots rest) - S (summary_slots rest) = 0). lia.
Qed.
Print Assumptions live_summary_bounds.
Print Assumptions live_summary_join.
Print Assumptions last_summary_member_releases_slot.

(* An offset summary is an eleven-inode block. Its cells are page starts,
   not a bitmap. Zero means absent; it cannot represent a header. *)
Definition offset_key (ino : nat) := (ino / 11, ino mod 11).
Definition offset_cell (page : nat) := if page <=? 255 then page else 0.
Definition offset_update (cells : nat -> nat) ino page query :=
  if (query / 11 =? ino / 11) && (query mod 11 =? ino mod 11)
  then offset_cell page else cells query.
Theorem offset_key_exact ino other : offset_key ino = offset_key other -> ino = other.
Proof.
  intro H. apply (f_equal (fun p => 11 * fst p + snd p)) in H.
  change (11 * (ino / 11) + ino mod 11 = 11 * (other / 11) + other mod 11) in H.
  rewrite <- (Nat.div_mod ino 11), <- (Nat.div_mod other 11) in H; auto.
Qed.
Theorem offset_set_exact cells ino page : page <= 255 ->
  offset_update cells ino page ino = page.
Proof.
  intro H. unfold offset_update, offset_cell. rewrite !Nat.eqb_refl.
  now rewrite (proj2 (Nat.leb_le page 255) H).
Qed.
Theorem offset_reject_large page : 255 < page -> offset_cell page = 0.
Proof. intro H. unfold offset_cell. now rewrite (proj2 (Nat.leb_gt page 255) H). Qed.
Theorem offset_clear_preserves_others cells ino page other : ino <> other ->
  offset_update cells ino page other = cells other.
Proof.
  intro H. unfold offset_update.
  destruct ((_ =? _) && (_ =? _)) eqn:E; [|reflexivity].
  apply Bool.andb_true_iff in E as [D M]. apply Nat.eqb_eq in D. apply Nat.eqb_eq in M.
  exfalso. apply H, offset_key_exact. unfold offset_key. now rewrite D, M.
Qed.
Print Assumptions offset_key_exact.
Print Assumptions offset_set_exact.
Print Assumptions offset_reject_large.
Print Assumptions offset_clear_preserves_others.

(* Project each range onto (generation, overlaps this request). Traverse
   the append-only per-inode list from its newest entry. Saturation can
   give two writes the same generation. The base is the maximum of the
   inode and dataset generations. *)
Fixpoint fence_order (ceiling : nat) (xs : list (nat * bool)) : Prop :=
  match xs with
  | [] => True
  | (g, _) :: rest => g <= ceiling /\ fence_order g rest
  end.
Fixpoint all_overlaps (xs : list (nat * bool)) : nat :=
  match xs with
  | [] => 0
  | (g, known) :: rest =>
      if known then Nat.max g (all_overlaps rest) else all_overlaps rest
  end.
Fixpoint newest_overlap (xs : list (nat * bool)) : nat :=
  match xs with
  | [] => 0
  | (g, known) :: rest => if known then g else newest_overlap rest
  end.
Lemma older_overlaps_bounded xs ceiling :
  fence_order ceiling xs -> all_overlaps xs <= ceiling.
Proof.
  revert ceiling. induction xs as [|[g known] rest IH]; simpl; intros cap H.
  - lia.
  - destruct H as [Hg Hrest]. specialize (IH g Hrest). destruct known; lia.
Qed.
Theorem newest_overlap_matches_scan xs ceiling base : fence_order ceiling xs ->
  Nat.max base (newest_overlap xs) = Nat.max base (all_overlaps xs).
Proof.
  revert ceiling. induction xs as [|[g known] rest IH]; simpl; intros cap H.
  - reflexivity.
  - destruct H as [_ Hrest]. destruct known.
    + rewrite (Nat.max_l g _ (older_overlaps_bounded rest g Hrest)). reflexivity.
    + exact (IH g Hrest).
Qed.
Print Assumptions newest_overlap_matches_scan.

(* The lock serializes validation, payload removal and cache fill.
   The generation here is the answer for the requested fence range;
   a disjoint write can retain its generation. *)
Definition guarded_insert (current observed : nat) (prior : option nat) :=
  if current <=? observed then Some observed else prior.
Definition guarded_copy (current : nat) (payload : option nat) :=
  match payload with
  | Some observed => if current <=? observed then Some observed else None
  | None => None
  end.
Theorem guarded_fill_cannot_follow_newer_fence current observed prior :
  observed < current -> guarded_insert current observed prior = prior.
Proof. intro H. unfold guarded_insert. apply Nat.leb_gt in H. now rewrite H. Qed.
Theorem guarded_copy_requires_current_generation current payload observed :
  guarded_copy current payload = Some observed -> current <= observed.
Proof.
  destruct payload as [stored|]; simpl; [| discriminate].
  destruct (current <=? stored) eqn:E; [| discriminate].
  intro H. injection H as <-. now apply Nat.leb_le in E.
Qed.
Theorem guarded_fence_evicts_before_next_copy current :
  guarded_copy current None = None.
Proof. reflexivity. Qed.
Print Assumptions guarded_fill_cannot_follow_newer_fence.
Print Assumptions guarded_copy_requires_current_generation.
Print Assumptions guarded_fence_evicts_before_next_copy.

(* One slot owner. An occupied slot remains unavailable after revocation;
   only its owner can finish (consume) or drop it. Rust's move-only token
   and the mount lock provide those premises. Payload admission is modeled
   by the boolean second result. *)
Inductive fill_slot := FillFree | FillLive (inode : nat) | FillRevoked.
Definition reserve_slot (ino : nat) (slot : fill_slot) : option fill_slot :=
  match slot with FillFree => Some (FillLive ino) | _ => None end.
Definition revoke_slot (changed : option nat) (slot : fill_slot) :=
  match slot with
  | FillLive ino =>
      match changed with
      | Some target => if target =? ino then FillRevoked else slot
      | None => FillRevoked
      end
  | _ => slot
  end.
Definition finish_slot (slot : fill_slot) :=
  (FillFree, match slot with FillLive _ => true | _ => false end).
Theorem revoked_slot_cannot_be_reused_or_admit changed fresh :
  revoke_slot changed FillRevoked = FillRevoked /\
  reserve_slot fresh (revoke_slot changed FillRevoked) = None /\
  finish_slot (revoke_slot changed FillRevoked) = (FillFree, false).
Proof. repeat split; reflexivity. Qed.
Theorem inode_change_revokes_its_fill ino :
  finish_slot (revoke_slot (Some ino) (FillLive ino)) = (FillFree, false).
Proof. simpl. now rewrite Nat.eqb_refl. Qed.
Theorem unrelated_write_preserves_fill ino target : ino <> target ->
  finish_slot (revoke_slot (Some target) (FillLive ino)) = (FillFree, true).
Proof. intro H. simpl. destruct (target =? ino) eqn:E; [apply Nat.eqb_eq in E; congruence | reflexivity]. Qed.
Theorem replacement_revokes_every_fill ino :
  finish_slot (revoke_slot None (FillLive ino)) = (FillFree, false).
Proof. reflexivity. Qed.
Print Assumptions revoked_slot_cannot_be_reused_or_admit.
Print Assumptions inode_change_revokes_its_fill.
Print Assumptions unrelated_write_preserves_fill.
Print Assumptions replacement_revokes_every_fill.

(* The owner reports the visible size from the same clipped view as
   the bytes. A ticket separately rejects an intervening replacement. *)
Definition observed_whole (live : bool) (offset request bytes : nat)
    (visible_size : option nat) : bool :=
  match visible_size with
  | Some size => live && (offset =? 0) && (size =? bytes) && (bytes <=? request)
  | None => false
  end.
Theorem prefix_cannot_be_whole live offset request bytes size :
  bytes < size -> observed_whole live offset request bytes (Some size) = false.
Proof. intro H. unfold observed_whole. destruct (size =? bytes) eqn:E.
  - apply Nat.eqb_eq in E. lia.
  - now rewrite andb_false_r.
Qed.
Theorem revoked_size_cannot_admit offset request bytes size :
  observed_whole false offset request bytes size = false.
Proof. now destruct size. Qed.
Print Assumptions prefix_cannot_be_whole.
Print Assumptions revoked_size_cannot_admit.

(* The session owns one pending read. The job owns the exact authorized
   view; completion neither grants a new view nor starts another read. *)
Definition admit_fixed_read (fixed live aligned credit : bool) (pending : option nat)
    (view : nat) : option nat :=
  match pending with
  | Some _ => pending
  | None => if fixed && live && aligned && credit then Some view else None
  end.
Definition fixed_read_completion (pending : option nat) := (None : option nat, pending).
Theorem pending_view_is_not_replaced fixed live aligned credit old new :
  fixed_read_completion (admit_fixed_read fixed live aligned credit (Some old) new)
  = (None, Some old).
Proof. reflexivity. Qed.
Theorem no_credit_starts_no_read fixed live aligned view :
  admit_fixed_read fixed live aligned false None view = None.
Proof. unfold admit_fixed_read. now rewrite andb_false_r. Qed.
Theorem mutable_view_starts_no_read live aligned credit view :
  admit_fixed_read false live aligned credit None view = None.
Proof. reflexivity. Qed.
Print Assumptions pending_view_is_not_replaced.
Print Assumptions no_credit_starts_no_read.
Print Assumptions mutable_view_starts_no_read.

(* Dispatch accounting is separate from cached bytes. Traffic that
   remains inline cannot create or retire a pending worker. *)
Inductive fixed_disposition := FixedDeferred | FixedInlineBusy | FixedInlineUnavailable.
Definition fixed_pending (pending : bool) (disposition : fixed_disposition) :=
  match disposition with FixedDeferred => true | _ => pending end.
Theorem inline_keeps_fixed_worker_gauge pending d : d <> FixedDeferred ->
  fixed_pending pending d = pending.
Proof. destruct d; simpl; congruence. Qed.
Theorem deferred_has_live_gauge pending : fixed_pending pending FixedDeferred = true.
Proof. reflexivity. Qed.
Print Assumptions inline_keeps_fixed_worker_gauge.
Print Assumptions deferred_has_live_gauge.

(* The writable reader can only reply from a checked current view or
   from the guarded live read. Neither path publishes payload copies. *)
Definition complete_pinned_read (same_view : bool) (verified : option nat)
    (visible : nat) : nat :=
  match same_view, verified with true, Some value => value | _, _ => visible end.
Theorem withdrawn_read_returns_live_bytes verified visible :
  complete_pinned_read false verified visible = visible.
Proof. reflexivity. Qed.
Theorem refused_plan_returns_live_bytes same_view visible :
  complete_pinned_read same_view None visible = visible.
Proof. now destruct same_view. Qed.
Print Assumptions withdrawn_read_returns_live_bytes.
Print Assumptions refused_plan_returns_live_bytes.

(* A missing view is not authority. Republish only the clean visible
   state with a valid binding and credit; an existing view is unchanged. *)
Definition refresh_open_view (bound clean credit : bool) (old : option nat)
    (visible : nat) : option nat :=
  match old with
  | Some _ => old
  | None => if bound && clean && credit then Some visible else None
  end.
Theorem dirty_read_cannot_refresh bound credit visible :
  refresh_open_view bound false credit None visible = None.
Proof. now destruct bound. Qed.
Theorem clean_refresh_uses_live_view visible :
  refresh_open_view true true true None visible = Some visible.
Proof. reflexivity. Qed.
Print Assumptions dirty_read_cannot_refresh.
Print Assumptions clean_refresh_uses_live_view.

(* The current view and held pin are mandatory. Either indexed copy can
   independently disqualify retained metadata. *)
Definition accepts_manifest_cache (view pin manifest receipt : bool) : bool :=
  view && pin && manifest && receipt.
Theorem manifest_cache_refuses_changed_receipt view pin manifest :
  accepts_manifest_cache view pin manifest false = false.
Proof. unfold accepts_manifest_cache; now destruct (view && pin && manifest). Qed.
Theorem manifest_cache_refuses_changed_payload view pin receipt :
  accepts_manifest_cache view pin false receipt = false.
Proof. now destruct view, pin. Qed.
Theorem manifest_cache_refuses_withdrawn_view pin manifest receipt :
  accepts_manifest_cache false pin manifest receipt = false.
Proof. reflexivity. Qed.
Print Assumptions manifest_cache_refuses_changed_receipt.
Print Assumptions manifest_cache_refuses_changed_payload.
Print Assumptions manifest_cache_refuses_withdrawn_view.

(* An attached worker uses the same mounted dataset after the pin drops.
   Failure of any identity check sends the reply to its guarded read. *)
Definition accepts_child_read
    (requested selected : nat) (view binding : bool) : bool :=
  Nat.eqb requested selected && view && binding.
Theorem child_read_refuses_sibling requested selected view binding :
  requested <> selected -> accepts_child_read requested selected view binding = false.
Proof.
  intros H. unfold accepts_child_read.
  apply Nat.eqb_neq in H. now rewrite H.
Qed.
Theorem child_read_refuses_withdrawn_view requested selected binding :
  accepts_child_read requested selected false binding = false.
Proof. unfold accepts_child_read. now destruct (Nat.eqb requested selected). Qed.
Print Assumptions child_read_refuses_sibling.
Print Assumptions child_read_refuses_withdrawn_view.

(* Joining a carrier releases its live entries before retiring the row.
   Pool activity already includes the retired dataset. *)
Definition retire_manifest_row (joined : bool) (retained pool_activity : nat)
    : option nat :=
  if joined && Nat.eqb retained 0 then Some pool_activity else None.
Theorem manifest_retire_preserves_pool_activity n :
  retire_manifest_row true 0 n = Some n.
Proof. reflexivity. Qed.
Theorem manifest_retire_requires_released_entries joined live n :
  retire_manifest_row joined (S live) n = None.
Proof. now destruct joined. Qed.
Print Assumptions manifest_retire_preserves_pool_activity.
Print Assumptions manifest_retire_requires_released_entries.

(* Transport refusal can retry. A complete frame has one verified result. *)
Definition vectored_frame_or_split {A : Type}
    (vector : option (option A)) (split : option A) : option A :=
  match vector with Some verified => verified | None => split end.
Theorem short_vectored_frame_uses_split {A} (split : option A) :
  vectored_frame_or_split None split = split.
Proof. reflexivity. Qed.
Theorem invalid_complete_vectored_frame_does_not_retry {A} (split : option A) :
  vectored_frame_or_split (Some None) split = None.
Proof. reflexivity. Qed.
Print Assumptions short_vectored_frame_uses_split.
Print Assumptions invalid_complete_vectored_frame_does_not_retry.

(* The identical checked header and tail enter the same frame verifier.
   Both transports must still pass the two receipt observations. *)
Definition ordinary_frame_read {A : Type} (before after : bool)
    (vector : option (option A)) (split : option A) : option A :=
  if before && after then vectored_frame_or_split vector split else None.

Theorem complete_transport_preserves_ordinary_receipt_gate
    {A : Type} before after (verified : option A) :
  ordinary_frame_read before after (Some verified) verified =
  ordinary_frame_read before after None verified.
Proof. now destruct before, after. Qed.
Print Assumptions complete_transport_preserves_ordinary_receipt_gate.


(* The verifier attests the checksum of these exact, untransformed bytes.
   Carrying it forward does not change the manifest comparison. *)
Theorem verified_frame_checksum_preserves_manifest_gate
    {Bytes : Type} (checksum : Bytes -> nat) bytes verified expected :
  checksum bytes = verified ->
  Nat.eqb verified expected = Nat.eqb (checksum bytes) expected.
Proof. now intros <-. Qed.
Print Assumptions verified_frame_checksum_preserves_manifest_gate.

(* Once the frame is checked, the range copy reads its payload suffix.
   The owned intermediate did not contribute bytes or authority. *)
Theorem plain_frame_range_reads_only_payload {A : Type}
    (prefix payload : list A) (offset count : nat) :
  firstn count (skipn (length prefix + offset) (prefix ++ payload)) =
  firstn count (skipn offset payload).
Proof. rewrite skipn_app, skipn_all2 by lia. now replace (_ - _) with offset by lia. Qed.
Print Assumptions plain_frame_range_reads_only_payload.

(* One mounted inode. Track (registered handles, pending last-link
   removal). The second component of each result requests a read fence.
   Only a release which removed a registered handle can take a reference.
   The later engine result does not undo that removal. *)
Definition remove_last_link (n : nat) : (nat * bool) * bool :=
  match n with 0 => ((0,false),true) | S k => ((S k,true),false) end.
Definition release_ref (registered : bool) (row : nat * bool) :=
  match registered, row with
  | true, (1, pending) => ((0,false),pending)
  | true, (S (S k), pending) => ((S k,pending),false)
  | _, _ => (row,false)
  end.
Theorem last_link_immediate_or_deferred n :
  snd (remove_last_link n) = true <-> n = 0.
Proof. destruct n; simpl; intuition discriminate. Qed.
Theorem release_fences_exactly_last_orphan registered n pending :
  snd (release_ref registered (n,pending)) = true <->
    registered = true /\ n = 1 /\ pending = true.
Proof. destruct registered, n as [|[|n]], pending; simpl; intuition discriminate. Qed.
Theorem other_handle_keeps_pending n :
  release_ref true (fst (remove_last_link (S (S n)))) = ((S n,true),false).
Proof. reflexivity. Qed.
Theorem stale_release_keeps_refs row : release_ref false row = (row,false).
Proof. reflexivity. Qed.
Theorem restored_link_keeps_generation n : snd (release_ref true (n,false)) = false.
Proof. now destruct n as [|[|n]]. Qed.
Print Assumptions last_link_immediate_or_deferred.
Print Assumptions release_fences_exactly_last_orphan.
Print Assumptions other_handle_keeps_pending.
Print Assumptions stale_release_keeps_refs.
Print Assumptions restored_link_keeps_generation.

(* Fully referenced cache under whole-file pressure. Flatten exact group
   bits into their (inode, generation, length) keys. Bounded retention can
   discard observed keys, but neither a new tag nor a rollover adds a key
   other than the observed request. Price the fill only after exact reuse. *)
Definition scan_key := (nat * nat * nat)%type.
Definition scan_key_eq (a b : scan_key) : bool :=
  let '(ino, gen, len) := a in
  let '(ino', gen', len') := b in
  (ino =? ino') && (gen =? gen') && (len =? len').

Lemma scan_key_eq_exact a b : scan_key_eq a b = true <-> a = b.
Proof.
  destruct a as [[i g] n], b as [[j h] m].
  simpl. repeat rewrite andb_true_iff. repeat rewrite Nat.eqb_eq.
  split; [intros [[-> ->] ->] | intros E; inversion E]; auto.
Qed.

Definition scan_seen (history : list scan_key) key :=
  existsb (scan_key_eq key) history.

Definition scan_publish (history : list scan_key) key funded
    (resident replacement : list nat * nat) :=
  if scan_seen history key && funded then replacement else resident.

Theorem first_seen_scan_keeps_residents_and_charge history key funded before after :
  ~ In key history -> scan_publish history key funded before after = before.
Proof.
  intros Absent. unfold scan_publish, scan_seen.
  destruct (existsb _ _) eqn:E; [|reflexivity].
  apply existsb_exists in E as [other [Present Equal]].
  apply scan_key_eq_exact in Equal. now subst other.
Qed.

Theorem exact_scan_return_still_requires_funding history key before after :
  In key history ->
  scan_publish history key false before after = before /\
  scan_publish history key true before after = after.
Proof.
  intros Present. unfold scan_publish, scan_seen.
  assert (Seen : existsb (scan_key_eq key) history = true).
  { apply existsb_exists. exists key. split; [exact Present|].
    now apply scan_key_eq_exact. }
  now rewrite Seen.
Qed.

Definition forget_scan_inode inode (history : list scan_key) :=
  filter (fun key => negb (fst (fst key) =? inode)) history.

Theorem scan_invalidation_cannot_supply_reuse history inode gen len :
  scan_seen (forget_scan_inode inode history) (inode, gen, len) = false.
Proof.
  unfold scan_seen. apply not_true_is_false. intros E.
  apply existsb_exists in E as [key [Present Equal]].
  apply scan_key_eq_exact in Equal. subst key.
  apply filter_In in Present as [_ Kept]. simpl in Kept.
  now rewrite Nat.eqb_refl in Kept.
Qed.

Print Assumptions first_seen_scan_keeps_residents_and_charge.
Print Assumptions exact_scan_return_still_requires_funding.
Print Assumptions scan_invalidation_cannot_supply_reuse.

(* The export uses the retained snapshot's view, not the live namespace.
   The offline claim pins a read-only mount's own kernel page identity.
   No file-open cache permission follows from a writable sibling or an
   unclaimed or unpinned projection. *)
Definition offline_snapshot_fixed (claimed member_read_only projected : bool) :=
  claimed && member_read_only && projected.

Theorem offline_snapshot_reopen_reads_the_projection claimed member_ro projected
    passive buffered reader resident snapshot offset size :
  (forall page, resident = Some page -> bytes page = bytes snapshot) ->
  reopen_read (keep_local_pages (offline_snapshot_fixed claimed member_ro projected)
      passive buffered reader) resident snapshot offset size =
  range (bytes snapshot) offset size.
Proof.
  intros Same. apply (proj1 (local_reopen_preserves_bytes_and_eof
    (offline_snapshot_fixed claimed member_ro projected) passive buffered reader
    resident snapshot offset size (fun _ => Same))).
Qed.

Theorem writable_sibling_cannot_enable_snapshot_page_reuse claimed projected passive buffered reader :
  keep_local_pages (offline_snapshot_fixed claimed false projected) passive buffered reader = false.
Proof. unfold offline_snapshot_fixed; now destruct claimed. Qed.

Print Assumptions offline_snapshot_reopen_reads_the_projection.
Print Assumptions writable_sibling_cannot_enable_snapshot_page_reuse.

(* A fixed buffered miss may move its existing fill ticket to the reply
   worker. The copy still uses the size of the selected view and its slot
   remains revoked if that inode is invalidated before completion. *)
Definition buffered_worker_allowed (fixed buffered miss : bool) :=
  fixed && buffered && miss.

Definition handoff_copy (live_slot : bool) (view : list nat) offset requested :=
  if live_slot then Some (firstn requested (skipn offset view), length view) else None.

Theorem buffered_worker_preserves_eof view offset requested data size :
  handoff_copy true view offset requested = Some (data, size) ->
  size = length view /\ length data = Nat.min requested (size - offset).
Proof.
  simpl. intros Reply. inversion Reply; subst.
  now rewrite length_firstn, length_skipn.
Qed.

Theorem revoked_buffered_worker_cannot_fill view offset requested :
  handoff_copy false view offset requested = None.
Proof. reflexivity. Qed.

Theorem writable_buffered_read_stays_inline miss :
  buffered_worker_allowed false true miss = false.
Proof. reflexivity. Qed.

Print Assumptions buffered_worker_preserves_eof.
Print Assumptions revoked_buffered_worker_cannot_fill.
Print Assumptions writable_buffered_read_stays_inline.

(* Candidate filtering runs under the donor cache guard. The governor
   checks the post-transfer balance for the whole discarded copy, not
   just the credit moved to the recipient. *)
Definition cold_victim_fundable donor used limit growth victim :=
  (growth <=? victim) && (used + growth <=? limit) &&
  (used + growth + victim <=? donor).

Definition select_cold_victim donor used limit growth victims :=
  find (cold_victim_fundable donor used limit growth) (firstn 8 victims).

Theorem selected_cold_victim_preserves_balance donor used limit growth victims victim :
  select_cold_victim donor used limit growth victims = Some victim ->
  In victim (firstn 8 victims) /\ growth <= victim /\
  used + growth <= limit /\ used + growth <= donor - victim.
Proof.
  unfold select_cold_victim. intro Found.
  apply find_some in Found as [Member Valid].
  unfold cold_victim_fundable in Valid. repeat rewrite andb_true_iff in Valid.
  destruct Valid as [[Enough Limit] Balance].
  apply Nat.leb_le in Enough, Limit, Balance. intuition lia.
Qed.

Theorem skip_unfundable_cold_copy donor used limit growth large small rest :
  cold_victim_fundable donor used limit growth large = false ->
  cold_victim_fundable donor used limit growth small = true ->
  select_cold_victim donor used limit growth (large :: small :: rest) = Some small.
Proof. unfold select_cold_victim; cbn [firstn find]; now intros -> ->. Qed.

Print Assumptions selected_cold_victim_preserves_balance.
Print Assumptions skip_unfundable_cold_copy.

(* The incoming page is a distinct, same-generation, fully observed page.
   Allocation precedes any sibling exchange. Only an exact refused key can
   use that exchange to pay for growth. Copy bytes stay under the cache guard. *)
Definition pair_growth (old incoming : list nat) prepared local repeated exchanged :=
  if prepared && (local || (repeated && exchanged))
  then (old ++ incoming, length old + length incoming)
  else (old, length old).

Theorem pair_refused_exchange_preserves_paid_page (old incoming : list nat) prepared repeated :
  pair_growth old incoming prepared false repeated false = (old, length old).
Proof. now destruct prepared, repeated. Qed.

Theorem pair_first_refusal_preserves_paid_page (old incoming : list nat) prepared exchanged :
  pair_growth old incoming prepared false false exchanged = (old, length old).
Proof. now destruct prepared. Qed.

Theorem pair_exact_repeat_installs_both_pages (old incoming : list nat) :
  pair_growth old incoming true false true true = (old ++ incoming, length (old ++ incoming)).
Proof. cbn. now rewrite app_length. Qed.

Theorem pair_failed_allocation_preserves_paid_page (old incoming : list nat) local repeated exchanged :
  pair_growth old incoming false local repeated exchanged = (old, length old).
Proof. reflexivity. Qed.

Print Assumptions pair_refused_exchange_preserves_paid_page.
Print Assumptions pair_first_refusal_preserves_paid_page.
Print Assumptions pair_exact_repeat_installs_both_pages.
Print Assumptions pair_failed_allocation_preserves_paid_page.

(* Restrict enumeration to the first five registry rows: four real probes
   plus room to skip the one requesting carrier. The caller supplies one
   rotation of the current inventory, without duplicate mounted datasets. *)
Definition sibling_probes (requester : nat) (mounts : list nat) :=
  firstn 4 (filter (fun donor => negb (donor =? requester)) (firstn 5 mounts)).

Theorem sibling_probes_are_bounded requester mounts :
  length (sibling_probes requester mounts) <= 4.
Proof. unfold sibling_probes. rewrite length_firstn. lia. Qed.

Theorem requester_is_not_a_sibling_probe requester mounts :
  ~ In requester (sibling_probes requester mounts).
Proof.
  unfold sibling_probes. intro H.
  assert (Member : In requester (filter (fun donor => negb (donor =? requester)) (firstn 5 mounts))).
  { rewrite <- (firstn_skipn 4 (filter (fun donor => negb (donor =? requester)) (firstn 5 mounts))).
    apply in_or_app. now left. }
  apply filter_In in Member as [_ Different].
  now rewrite Nat.eqb_refl in Different.
Qed.

Theorem fourth_sibling_after_requester_is_probed self a b c d rest :
  a <> self -> b <> self -> c <> self -> d <> self ->
  sibling_probes self (self :: a :: b :: c :: d :: rest) = [a; b; c; d].
Proof.
  intros A B C D. apply Nat.eqb_neq in A, B, C, D.
  unfold sibling_probes. cbn [firstn filter].
  now rewrite Nat.eqb_refl, A, B, C, D.
Qed.

Print Assumptions sibling_probes_are_bounded.
Print Assumptions requester_is_not_a_sibling_probe.
Print Assumptions fourth_sibling_after_requester_is_probed.

(* An admitted ordinary overwrite stays below the observed EOF. Only a
   complete cluster whose occupied ranges all miss the write survives. *)
Definition slot_disjoint (base width start stop slot : nat) :=
  (stop <=? base + slot * width) || (base + S slot * width <=? start).

Definition keep_overwrite_cluster (trusted complete : bool)
    (base width start stop eof : nat) (slots : list nat) :=
  trusted && complete && (start <? stop) && (stop <=? eof) &&
  forallb (slot_disjoint base width start stop) slots.

Theorem kept_cluster_never_serves_an_overwritten_byte
    trusted complete base width start stop eof slots slot byte :
  keep_overwrite_cluster trusted complete base width start stop eof slots = true ->
  In slot slots -> base + slot * width <= byte < base + S slot * width ->
  byte < start \/ stop <= byte.
Proof.
  unfold keep_overwrite_cluster. rewrite andb_true_iff.
  intros [_ Disjoint] Slot Covered.
  rewrite forallb_forall in Disjoint. specialize (Disjoint slot Slot).
  unfold slot_disjoint in Disjoint. rewrite orb_true_iff, !Nat.leb_le in Disjoint. lia.
Qed.

Theorem kept_cluster_stays_within_overwrite_authority
    trusted complete base width start stop eof slots :
  keep_overwrite_cluster trusted complete base width start stop eof slots = true ->
  trusted = true /\ complete = true /\ start < stop /\ stop <= eof.
Proof.
  unfold keep_overwrite_cluster. repeat rewrite andb_true_iff.
  rewrite Nat.ltb_lt, Nat.leb_le. tauto.
Qed.

Print Assumptions kept_cluster_never_serves_an_overwritten_byte.
Print Assumptions kept_cluster_stays_within_overwrite_authority.

(* The adapter supplies the accepted bytes only after a trusted, full,
   in-file overwrite. Cache publication is under the same engine guard. *)
Definition overwrite_byte {A : Type} (before payload : nat -> A)
    (start stop address : nat) : A :=
  if (start <=? address) && (address <? stop)
  then payload (address - start) else before address.

Definition refresh_window_byte {A : Type} (before payload : nat -> A)
    (base width start stop slot byte : nat) : A :=
  let lo := base + slot * width in
  let address := lo + byte in
  if (Nat.max lo start <=? address) && (address <? Nat.min (lo + width) stop)
  then payload (address - start) else before address.

Theorem refreshed_window_matches_authoritative_overwrite
    (A : Type) (before payload : nat -> A) base width start stop slot byte :
  byte < width ->
  refresh_window_byte before payload base width start stop slot byte =
  overwrite_byte before payload start stop (base + slot * width + byte).
Proof.
  intro Covered. unfold refresh_window_byte, overwrite_byte.
  assert ((Nat.max (base + slot * width) start <=? base + slot * width + byte)
    = (start <=? base + slot * width + byte)) as Lower.
  { destruct (start <=? base + slot * width + byte) eqn:B;
    [apply Nat.leb_le in B; apply Nat.leb_le |
     apply Nat.leb_gt in B; apply Nat.leb_gt]; lia. }
  assert ((base + slot * width + byte <? Nat.min (base + slot * width + width) stop)
    = (base + slot * width + byte <? stop)) as Upper.
  { destruct (base + slot * width + byte <? stop) eqn:B;
    [apply Nat.ltb_lt in B; apply Nat.ltb_lt |
     apply Nat.ltb_ge in B; apply Nat.ltb_ge]; lia. }
  now rewrite Lower, Upper.
Qed.

Theorem accepted_overwrite_reads_only_supplied_bytes start length address :
  start <= address < start + length -> address - start < length.
Proof. lia. Qed.

Print Assumptions refreshed_window_matches_authoritative_overwrite.
Print Assumptions accepted_overwrite_reads_only_supplied_bytes.

(* The accepted interval may cross the gap between the separate header and
   the first packed body. Body ranks are relative to the end of the header. *)
Theorem header_and_body_refresh_are_exact
    (A : Type) (before payload : nat -> A) header base width start stop slot byte :
  header <= base -> byte < width ->
  (forall h, h < header ->
    refresh_window_byte before payload 0 header start stop 0 h =
    overwrite_byte before payload start stop h) /\
  (header <= header + slot * width + byte /\
   refresh_window_byte before payload base width start stop slot byte =
   overwrite_byte before payload start stop (base + slot * width + byte)).
Proof.
  intros Extent Covered. split.
  - intros h H. replace h with (0 + 0 * header + h) at 2 by lia.
    now apply refreshed_window_matches_authoritative_overwrite.
  - split. lia. now apply refreshed_window_matches_authoritative_overwrite.
Qed.
Print Assumptions header_and_body_refresh_are_exact.

(* One accepted callback can copy multiple disjoint resident intersections.
   Rejection or a zero-byte refresh contributes no activity. *)
Definition refresh_sample (copied : option nat) : nat * nat :=
  match copied with
  | Some (S n) => (1, S n)
  | _ => (0, 0)
  end.

Definition sum_refresh (a b : nat * nat) : nat * nat :=
  (fst a + fst b, snd a + snd b).

Theorem refresh_sample_counts_only_copied_bytes copied :
  match copied with
  | Some n => snd (refresh_sample copied) = n /\
              (fst (refresh_sample copied) = 1 <-> 0 < n)
  | None => refresh_sample copied = (0, 0)
  end.
Proof.
  destruct copied as [[|n]|]; simpl.
  - split. reflexivity. split. discriminate. lia.
  - split. reflexivity. split. lia. reflexivity.
  - reflexivity.
Qed.

Theorem retiring_refresh_activity_preserves_pool_totals retired mount remaining :
  sum_refresh (sum_refresh retired mount) remaining =
  sum_refresh retired (sum_refresh mount remaining).
Proof. unfold sum_refresh; simpl; now rewrite !Nat.add_assoc. Qed.

Print Assumptions refresh_sample_counts_only_copied_bytes.
Print Assumptions retiring_refresh_activity_preserves_pool_totals.

(* Replace the accepted subrange, not the file extent. A cached complete
   copy may already have the wrong size for the requested interval, in
   which case the adapter drops it instead of clipping the overwrite. *)
Definition refresh_complete_copy (cached payload : list nat) offset cap : option (list nat) :=
  if (0 <? length payload) && (length payload <=? cap) &&
     (offset + length payload <=? length cached)
  then Some (firstn offset cached ++ payload ++ skipn (offset + length payload) cached)
  else None.

Theorem complete_refresh_preserves_extent_and_replaces_exact_range
    cached payload offset cap next :
  refresh_complete_copy cached payload offset cap = Some next ->
  length next = length cached /\
  firstn offset next = firstn offset cached /\
  range next offset (length payload) = payload /\
  skipn (offset + length payload) next = skipn (offset + length payload) cached /\
  range next (length cached) 1 = [].
Proof.
  unfold refresh_complete_copy.
  destruct (_ && _) eqn:Bound; [|discriminate].
  apply andb_true_iff in Bound as [_ Fits]. apply Nat.leb_le in Fits.
  intros H; inversion H; subst next; clear H.
  assert (Len : length (firstn offset cached) = offset) by (rewrite length_firstn; lia).
  assert (Full : length (firstn offset cached ++ payload ++ skipn (offset + length payload) cached)
      = length cached) by (rewrite !length_app, Len, length_skipn; lia).
  split; [exact Full|].
  split.
  - rewrite firstn_app, <- Len at 1. rewrite firstn_all, Len, Nat.sub_diag. now rewrite app_nil_r.
  - split.
    + unfold range. rewrite skipn_app, Len. rewrite skipn_all2 by lia.
      rewrite Nat.sub_diag. simpl. rewrite firstn_app, firstn_all, Nat.sub_diag. now rewrite app_nil_r.
    + split.
      * rewrite skipn_app, Len. rewrite skipn_all2 by lia. simpl.
        replace (offset + length payload - offset) with (length payload) by lia.
        rewrite skipn_app, skipn_all, Nat.sub_diag. reflexivity.
      * unfold range. rewrite <- Full at 1. rewrite skipn_all. reflexivity.
Qed.

Print Assumptions complete_refresh_preserves_extent_and_replaces_exact_range.

(* A successful keep-size punch selects zeroes, not a new extent. The
   engine-locked old extent must match the complete cached length. *)
Definition refresh_punched_copy cached visible offset width cap : option (list nat) :=
  if length cached =? visible then
    refresh_complete_copy cached (repeat 0 width) offset cap
  else None.

Theorem punched_copy_exact cached visible offset width cap next :
  refresh_punched_copy cached visible offset width cap = Some next ->
  length next = visible /\
  firstn offset next = firstn offset cached /\
  range next offset width = repeat 0 width /\
  skipn (offset + width) next = skipn (offset + width) cached /\
  range next visible 1 = [].
Proof.
  unfold refresh_punched_copy. destruct (length cached =? visible) eqn:Size; [|discriminate].
  apply Nat.eqb_eq in Size. intro Kept.
  apply complete_refresh_preserves_extent_and_replaces_exact_range in Kept.
  now rewrite repeat_length, Size in Kept.
Qed.

Theorem punched_copy_refuses_different_extent cached visible offset width cap :
  length cached <> visible -> refresh_punched_copy cached visible offset width cap = None.
Proof. intro Wrong. unfold refresh_punched_copy. now rewrite (proj2 (Nat.eqb_neq _ _) Wrong). Qed.

Print Assumptions punched_copy_exact.
Print Assumptions punched_copy_refuses_different_extent.

(* The initial observation is not a write witness. A resize can run
   before the writer takes the owner lock for its accepted write. *)
Definition refresh_extent_witness (seen current offset accepted requested : nat) : bool :=
  (seen =? current) && (offset + requested <=? current) && (accepted =? requested).

Theorem refresh_witness_requires_the_current_extent seen current offset accepted requested :
  refresh_extent_witness seen current offset accepted requested = true ->
  seen = current /\ offset + accepted <= current /\ accepted = requested.
Proof.
  unfold refresh_extent_witness. intros H.
  apply andb_true_iff in H as [H Accepted].
  apply andb_true_iff in H as [Same Bound].
  apply Nat.eqb_eq in Same, Accepted. apply Nat.leb_le in Bound. subst. auto.
Qed.

Theorem refresh_witness_rejects_growth_after_shrink seen current offset requested :
  current < offset + requested <= seen ->
  refresh_extent_witness seen current offset requested requested = false.
Proof.
  intro Limits. unfold refresh_extent_witness.
  assert ((offset + requested <=? current) = false) as Outside by (apply Nat.leb_gt; lia).
  rewrite Outside. now destruct (seen =? current).
Qed.

Print Assumptions refresh_witness_requires_the_current_extent.
Print Assumptions refresh_witness_rejects_growth_after_shrink.

(* The adapter enables the mixed byte allowance only when the incoming
   file and every resident have the same weight and tables do not grow.
   Outsized or heterogeneous replacement still uses the ordinary clock. *)
Definition uniform_byte_pressure cap tables slots resident width : Prop :=
  0 < width /\ resident < slots /\
  tables + resident * width <= cap < tables + (resident + 1) * width.

Theorem one_equal_victim_funds_the_byte_replacement cap tables slots resident width :
  0 < resident ->
  uniform_byte_pressure cap tables slots resident width ->
  tables + (resident - 1) * width + width <= cap /\
  cap < tables + resident * width + width /\ (resident - 1 + 1 < slots).
Proof. unfold uniform_byte_pressure. intros Positive [_ [Slots Capacity]]. nia. Qed.

(* Count one admission per victim. A scan the size of the original set
   can use at most two turns through the cold tail during the allowance.
   The model bounds the allowance; the adapter's clock still picks victims. *)
Definition mixed_byte_allowance hot cold := hot - cold.

Theorem mixed_byte_scan_spends_only_two_cold_turns hot cold :
  0 < cold < hot ->
  hot + cold - mixed_byte_allowance hot cold = 2 * cold.
Proof. unfold mixed_byte_allowance. lia. Qed.

(* In this epoch, a hit leaves remaining unchanged. An exact immediate
   repeat is not bypassed. A distinct skipped fill consumes one credit. *)
Definition mixed_byte_attempt remaining immediate_repeat : bool * nat :=
  match remaining, immediate_repeat with
  | S n, false => (true, n)
  | n, _ => (false, n)
  end.

Theorem mixed_byte_repeat_always_gets_an_admission_attempt remaining :
  mixed_byte_attempt remaining true = (false, remaining).
Proof. destruct remaining; reflexivity. Qed.

Theorem mixed_byte_bypass_decreases_allowance remaining repeat after :
  mixed_byte_attempt remaining repeat = (true, after) -> after < remaining.
Proof. destruct remaining, repeat; simpl; intro H; try discriminate; inversion H; lia. Qed.

Print Assumptions one_equal_victim_funds_the_byte_replacement.
Print Assumptions mixed_byte_scan_spends_only_two_cold_turns.
Print Assumptions mixed_byte_repeat_always_gets_an_admission_attempt.
Print Assumptions mixed_byte_bypass_decreases_allowance.

(* Weighted bypass leaves replacement untouched. A skipped fill spends
   its entire width from a nonrenewable allowance for this epoch. *)
Definition weighted_scan_attempt budget width repeat : bool * nat :=
  if (negb repeat && (0 <? width) && (width <=? budget))%bool
  then (true, budget - width) else (false, budget).

Theorem weighted_scan_bypass_spends_positive_bytes budget width repeat rest :
  weighted_scan_attempt budget width repeat = (true, rest) ->
  repeat = false /\ 0 < width /\ rest + width = budget /\ rest < budget.
Proof.
  unfold weighted_scan_attempt.
  destruct (_ && _) eqn:ok; [|discriminate].
  apply andb_true_iff in ok as [ok Enough].
  apply andb_true_iff in ok as [Fresh Positive].
  apply negb_true_iff in Fresh. apply Nat.ltb_lt in Positive. apply Nat.leb_le in Enough.
  intro Result. inversion Result; subst rest. split; [exact Fresh|lia].
Qed.

Theorem weighted_scan_remembered_repeat_or_exhaustion budget width repeat :
  repeat = true \/ budget < width -> weighted_scan_attempt budget width repeat = (false, budget).
Proof.
  unfold weighted_scan_attempt. intros [-> | Exhausted]; [reflexivity|].
  assert ((width <=? budget) = false) as No by (apply Nat.leb_gt; lia).
  now rewrite No, andb_false_r.
Qed.

Fixpoint weighted_scan_spent budget (widths : list nat) :=
  match widths with
  | [] => 0
  | width :: tail =>
      let '(skip, rest) := weighted_scan_attempt budget width false in
      (if skip then width else 0) + weighted_scan_spent rest tail
  end.

Theorem weighted_scan_epoch_never_spends_more_than_resident_bytes widths budget :
  weighted_scan_spent budget widths <= budget.
Proof.
  revert budget. induction widths as [|width tail IH]; intro budget; simpl; [lia|].
  destruct (weighted_scan_attempt budget width false) as [skip rest] eqn:Decision.
  destruct skip.
  - apply weighted_scan_bypass_spends_positive_bytes in Decision. specialize (IH rest). lia.
  - unfold weighted_scan_attempt in Decision. destruct (_ && _); inversion Decision; subst. apply IH.
Qed.

Print Assumptions weighted_scan_bypass_spends_positive_bytes.
Print Assumptions weighted_scan_remembered_repeat_or_exhaustion.
Print Assumptions weighted_scan_epoch_never_spends_more_than_resident_bytes.

(* The cold-tail maximum and warm-head width are fixed for the epoch.
   Filter ineligible widths before they can spend the shared byte allowance. *)
Definition smaller_tail_width cold_max hot_width width : bool :=
  (cold_max <? width) && (width <=? hot_width).

Definition smaller_tail_attempt cold_max hot_width budget width repeat :=
  if smaller_tail_width cold_max hot_width width
  then weighted_scan_attempt budget width repeat else (false, budget).

Theorem smaller_tail_bypass_respects_both_widths cold_max hot_width budget width repeat rest :
  smaller_tail_attempt cold_max hot_width budget width repeat = (true, rest) ->
  cold_max < width <= hot_width /\ repeat = false /\ rest + width = budget.
Proof.
  unfold smaller_tail_attempt, smaller_tail_width.
  destruct (_ && _) eqn:Bounds; [|discriminate].
  apply andb_true_iff in Bounds as [Above Below].
  apply Nat.ltb_lt in Above. apply Nat.leb_le in Below.
  intro Kept. apply weighted_scan_bypass_spends_positive_bytes in Kept.
  destruct Kept as [Fresh [_ [Spent _]]]. repeat split; assumption.
Qed.

Theorem smaller_tail_varied_widths_share_one_allowance cold_max hot_width budget widths :
  weighted_scan_spent budget (filter (smaller_tail_width cold_max hot_width) widths) <= budget.
Proof. apply weighted_scan_epoch_never_spends_more_than_resident_bytes. Qed.

Print Assumptions smaller_tail_bypass_respects_both_widths.
Print Assumptions smaller_tail_varied_widths_share_one_allowance.


(* The first funded refill consumes a prefix of the cold tail. CLOCK
   has already passed the hot head once. Treat only those old survivors
   as zero-chance, before appending the new fill. We model queue identity
   and weight here; the adapter still prices and commits that first refill
   with the ordinary CLOCK. *)
Definition handoff_queue (cold aged : list (nat * nat)) fresh :=
  cold ++ aged ++ [fresh].

Theorem handoff_removes_no_extra_bytes cold aged fresh :
  fold_right (fun entry bytes => snd entry + bytes) 0 (handoff_queue cold aged fresh) =
  fold_right (fun entry bytes => snd entry + bytes) 0 (cold ++ aged) + snd fresh.
Proof.
  unfold handoff_queue. rewrite app_assoc. remember (cold ++ aged) as residents.
  clear Heqresidents cold aged. induction residents as [|[id weight] rest IH]; simpl; lia.
Qed.

(* With no intervening hits, old zero-chance files are selected before
   any of the new files, including across multi-victim refills. *)
Fixpoint handoff_old_first A (old fresh : list A) (fills : list A) : list A :=
  match old, fills with
  | _ :: survivors, copy :: rest => handoff_old_first A survivors (fresh ++ [copy]) rest
  | _, _ => old ++ fresh
  end.

Theorem handoff_keeps_fills_until_old_entries_drain A (old fresh fills : list A) :
  length fills <= length old ->
  handoff_old_first A old fresh fills = skipn (length fills) old ++ fresh ++ fills.
Proof.
  revert old fresh. induction fills as [|copy rest IH]; intros [|entry old] fresh Enough;
    simpl in *; try lia; try now rewrite app_nil_r.
  rewrite IH by lia. now rewrite <- app_assoc.
Qed.

Print Assumptions handoff_removes_no_extra_bytes.
Print Assumptions handoff_keeps_fills_until_old_entries_drain.

(* Accounted bytes and mount activity come from different samples.
   Availability of the data owner is not a cache-projection input. *)
Definition cache_only_sample registry ledger retired mounts : option (nat * option nat) :=
  match registry, ledger with
  | true, Some charged =>
      Some (charged, if retired && forallb fst mounts
                     then Some (fold_right (fun m hits => snd m + hits) 0 mounts)
                     else None)
  | _, _ => None
  end.

Theorem cache_only_missing_registry_or_ledger_refuses registry ledger retired mounts :
  registry = false \/ ledger = None -> cache_only_sample registry ledger retired mounts = None.
Proof. intros [Absent | Absent]; rewrite Absent; [reflexivity | destruct registry; reflexivity]. Qed.

Theorem cache_only_reports_no_partial_mount_total ledger retired mounts :
  retired = false \/ In (false, 0) mounts ->
  cache_only_sample true (Some ledger) retired mounts = Some (ledger, None).
Proof.
  intros [-> | Missing]; simpl; [reflexivity |].
  destruct retired; [|reflexivity].
  destruct (forallb fst mounts) eqn:Coverage; [|reflexivity].
  apply forallb_forall with (x := (false, 0)) in Coverage; [discriminate | exact Missing].
Qed.

Print Assumptions cache_only_missing_registry_or_ledger_refuses.
Print Assumptions cache_only_reports_no_partial_mount_total.

(* The governor owns the captured ledger. Rendering may reorder these
   rows, but must not reread pressure or substitute unpartitioned use. *)
From Stdlib Require Import Sorting.Permutation.

Definition positive_charge (row : nat * nat) := 0 <? snd row.
Definition charge_rows (ledger : list (nat * nat)) := filter positive_charge ledger.

Theorem positive_charge_projection_matches_pressure (pressure : (nat * nat) -> nat)
    (ledger : list (nat * nat)) :
  map fst (filter (fun row => positive_charge (fst row))
                  (map (fun row => (row, pressure row)) ledger)) = charge_rows ledger.
Proof.
  induction ledger as [|row ledger IH]; simpl; [reflexivity|].
  unfold charge_rows in *. simpl. destruct (positive_charge row); simpl; now rewrite IH.
Qed.

Definition sum_charge (rows : list (nat * nat)) : nat :=
  fold_right (fun row total => snd row + total) 0 rows.

Theorem sort_after_charge_capture_preserves_total captured ordered :
  Permutation captured ordered -> sum_charge captured = sum_charge ordered.
Proof. intro H. induction H; simpl; lia. Qed.

Print Assumptions positive_charge_projection_matches_pressure.
Print Assumptions sort_after_charge_capture_preserves_total.

(* Close has no new source of bytes. It can keep an already-current
   copy only when the carrier and close outcome allow it. *)
Definition writer_close_copy eligible clean linked released (resident : option (list nat)) :=
  if eligible && clean && linked && released then resident else None.

Theorem writer_close_retains_only_current eligible clean linked released authoritative resident payload :
  (forall bytes, resident = Some bytes -> bytes = authoritative) ->
  writer_close_copy eligible clean linked released resident = Some payload ->
  payload = authoritative /\ clean = true /\ linked = true /\ released = true.
Proof.
  unfold writer_close_copy.
  destruct eligible, clean, linked, released; simpl; intros Current Close;
    try discriminate; auto.
Qed.

Theorem uncertain_writer_flush_discards_copy resident :
  writer_close_copy true true true false resident = None.
Proof. reflexivity. Qed.

Print Assumptions writer_close_retains_only_current.
Print Assumptions uncertain_writer_flush_discards_copy.

(* SETATTR can fail after resize publishes. The fence follows publication,
   not the final reply. An existing hit or late fill then has no authority. *)
Definition resize_read_authority {A : Type} (published : bool)
    (resident : option A) (pending : bool) :=
  if published then (None, false) else (resident, pending).

Theorem published_resize_rejects_resident_and_late_fill (old : option (list nat)) pending :
  resize_read_authority true old pending = (None, false).
Proof. reflexivity. Qed.

Theorem refused_resize_preserves_read_authority (old : option (list nat)) pending :
  resize_read_authority false old pending = (old, pending).
Proof. reflexivity. Qed.

Print Assumptions published_resize_rejects_resident_and_late_fill.
Print Assumptions refused_resize_preserves_read_authority.

(* The copied length witnesses publication. Failure while updating mirrors
   can change the reply but cannot restore authority to the old copy. *)
Definition copy_read_authority {A : Type} (copied : option nat)
    (resident : option A) (pending : bool) :=
  match copied with
  | Some (S _) => (None, false)
  | _ => (resident, pending)
  end.

Theorem positive_copy_retires_old_read_authority (n : nat)
    (old : option (list nat)) pending :
  copy_read_authority (Some (S n)) old pending = (None, false).
Proof. reflexivity. Qed.

Theorem empty_or_refused_copy_keeps_read_authority (copied : option nat)
    (old : option (list nat)) pending :
  copied = None \/ copied = Some 0 -> copy_read_authority copied old pending = (old, pending).
Proof. intros [-> | ->]; reflexivity. Qed.

Print Assumptions positive_copy_retires_old_read_authority.
Print Assumptions empty_or_refused_copy_keeps_read_authority.

(* The compact form retains only the checked length and the same fence. *)
Definition encode_zero (data : list nat) :=
  if forallb (Nat.eqb 0) data then Some (length data) else None.

Lemma zero_body_exact data :
  forallb (Nat.eqb 0) data = true -> repeat 0 (length data) = data.
Proof.
  induction data as [|x xs IH]; simpl; [reflexivity|].
  destruct x; simpl; [intros H; now rewrite (IH H)|discriminate].
Qed.

Theorem compact_zero_same_reply cached current offset size len :
  encode_zero (bytes cached) = Some len ->
  cache_reply (File (generation cached) (repeat 0 len)) current offset size =
  cache_reply cached current offset size.
Proof.
  unfold encode_zero. destruct (forallb (Nat.eqb 0) (bytes cached)) eqn:Zero;
    [|discriminate].
  intros H; inversion H; subst. rewrite (zero_body_exact _ Zero).
  now destruct cached.
Qed.

(* Table credit changes even when there is no per-file payload. *)
Definition compact_room occupied limit payload new_table cap :=
  (occupied <? limit) && (payload + new_table <=? cap).

Theorem compact_zero_fits_both_limits occupied limit payload new_table cap :
  compact_room occupied limit payload new_table cap = true ->
  S occupied <= limit /\ payload + new_table <= cap.
Proof.
  unfold compact_room.
  rewrite andb_true_iff, Nat.ltb_lt, Nat.leb_le. lia.
Qed.

Print Assumptions compact_zero_same_reply.
Print Assumptions compact_zero_fits_both_limits.

(* The adapter already published a complete write under the engine lock.
   Model only an overwrite whose end stays within the old file. *)
Definition overwrite_body (old : list nat) offset patch :=
  firstn offset old ++ patch ++ skipn (offset + length patch) old.

Definition zero_overwrite_allowed eof offset bound (patch : list nat) :=
  (0 <? length patch) && (length patch <=? bound) &&
  (offset + length patch <=? eof) && forallb (Nat.eqb 0) patch.

Definition zero_overwrite_publish eof offset bound (patch : list nat) :=
  (if zero_overwrite_allowed eof offset bound patch then Some eof else None,
   false). (* An old fill for the written inode may no longer publish. *)

Lemma firstn_zero_body n eof :
  n <= eof -> firstn n (repeat 0 eof) = repeat 0 n.
Proof.
  revert eof; induction n as [|n IH]; destruct eof as [|eof]; simpl; intros H;
    try reflexivity; try lia.
  f_equal. apply IH. lia.
Qed.

Lemma skipn_zero_body n eof :
  skipn n (repeat 0 eof) = repeat 0 (eof - n).
Proof.
  revert eof; induction n as [|n IH]; destruct eof; simpl; try reflexivity.
  apply IH.
Qed.

Theorem retained_zero_overwrite_keeps_bytes_and_fences_old_fill
    eof offset bound patch retained pending :
  zero_overwrite_publish eof offset bound patch = (Some retained, pending) ->
  retained = eof /\ pending = false /\
  overwrite_body (repeat 0 eof) offset patch = repeat 0 retained.
Proof.
  unfold zero_overwrite_publish.
  destruct (zero_overwrite_allowed eof offset bound patch) eqn:Allowed;
    [|discriminate].
  intros H; inversion H; subst retained pending; clear H.
  split; [reflexivity|]. split; [reflexivity|].
  unfold zero_overwrite_allowed in Allowed.
  repeat rewrite andb_true_iff in Allowed.
  destruct Allowed as [[[_ _] Extent] Zero].
  apply Nat.leb_le in Extent.
  unfold overwrite_body.
  rewrite firstn_zero_body by lia.
  rewrite skipn_zero_body.
  set (width := length patch) in *.
  rewrite <- (zero_body_exact _ Zero).
  fold width.
  rewrite app_assoc, <- !repeat_app.
  f_equal. lia.
Qed.

Theorem rejected_zero_overwrite_retires_bytes_and_old_fill eof offset bound patch :
  zero_overwrite_allowed eof offset bound patch = false ->
  zero_overwrite_publish eof offset bound patch = (None, false).
Proof. unfold zero_overwrite_publish; now intros ->. Qed.

Print Assumptions retained_zero_overwrite_keeps_bytes_and_fences_old_fill.
Print Assumptions rejected_zero_overwrite_retires_bytes_and_old_fill.
