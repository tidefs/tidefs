(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder CachePublish BlockCacheRead.
Import ListNotations.

(* One authenticated response correlates to one holder, its grant, and a
   block at the exact applied Pool view. The non-Byzantine voter uses the
   canonical reader at that view. In this model, [frames_at] names those two
   exact encoded fragments; it is not a second map or root. The peer cannot
   choose the reference for either fragment or substitute a payload reply. *)
Record identity := BlockAt {
 pool : nat; dataset : nat; capacity : nat; applied : nat; root : nat; block : nat
}.
(* Grants for two readers can be applied at different indices. Check the
   exact index in correlation; it is not part of the immutable frame key. *)
Definition frame_location a := (pool a, dataset a, capacity a, root a, block a).
Definition same_block a b := (pool a =? pool b) && (dataset a =? dataset b) &&
 (capacity a =? capacity b) && (applied a =? applied b) && (root a =? root b) &&
 (block a =? block b).
Lemma same_block_exact a b : same_block a b=true <-> a=b.
Proof. unfold same_block. rewrite !andb_true_iff,!Nat.eqb_eq.
 destruct a,b; simpl; intuition congruence. Qed.
Record request := Query {
 requested : identity; holder_id : nat; incarnation : nat; grant_serial : nat; round : nat
}.
Definition same_request a b := same_block (requested a) (requested b) &&
 (holder_id a =? holder_id b) && (incarnation a =? incarnation b) &&
 (grant_serial a =? grant_serial b) && (round a =? round b).
Lemma same_request_exact a b : same_request a b=true <-> a=b.
Proof. unfold same_request. rewrite !andb_true_iff,!Nat.eqb_eq,same_block_exact.
 destruct a,b; simpl; intuition congruence. Qed.
Definition block_in_range q := block (requested q) <? capacity (requested q).
Record witness := Witness { answered : request; first : nat; second : nat }.
Definition mint (frames_at : (nat * nat * nat * nat * nat) -> nat * nat) q :=
 let '(a,b) := frames_at (frame_location (requested q)) in Witness q a b.
Definition admit trusted q (w : witness) :=
 if trusted && block_in_range q && same_request q (answered w)
 then Some [first w;second w] else None.
Theorem canonical_witness_exact frames_at q sent trusted refs :
 admit trusted q (mint frames_at sent)=Some refs ->
 trusted=true /\ q=sent /\ block (requested q)<capacity (requested q) /\
 refs=[fst (frames_at (frame_location (requested q)));snd (frames_at (frame_location (requested q)))].
Proof.
 unfold mint. destruct (frames_at (frame_location (requested sent))) as [a b] eqn:F.
 unfold admit; cbn [answered first second].
 destruct (trusted && block_in_range q && same_request q sent) eqn:B; [|discriminate].
 intros [= <-]. apply andb_true_iff in B as [B E]. apply same_request_exact in E.
 apply andb_true_iff in B as [T R]. apply Nat.ltb_lt in R.
 subst sent; rewrite F; simpl; auto.
Qed.
Theorem equal_block_gives_equal_fragments frames_at a b : frame_location (requested a)=frame_location (requested b) ->
 (first (mint frames_at a),second (mint frames_at a)) =
 (first (mint frames_at b),second (mint frames_at b)).
Proof. intro E. unfold mint. rewrite E. now destruct (frames_at (frame_location (requested b))). Qed.

(* Selection binds an immutable placement while the exact reader is open.
   A successful detached read supplies only that placement's verified block.
   Completion checks the same offer again, without spending another round. *)
Definition detached_witness frames_at q initially_open still_open verified :=
 if initially_open && still_open && verified then Some (mint frames_at q) else None.

Theorem detached_witness_refuses_closed frames_at q initially_open verified :
 detached_witness frames_at q initially_open false verified = None.
Proof. now destruct initially_open. Qed.

Theorem detached_witness_matches_locked frames_at q start finish verified w :
 detached_witness frames_at q start finish verified = Some w ->
 start = true /\ finish = true /\ verified = true /\ w = mint frames_at q.
Proof. destruct start, finish, verified; simpl; intros E; try discriminate; now inversion E. Qed.

(* An admitted slot belongs to the I/O job, not to the socket awaiting
   it. Queueing cannot submit without a free slot. Closing the socket
   removes the recipient without returning that job's credit. *)
Inductive witness_slot := WitnessIdle | WitnessBusy (waiting : bool).
Definition witness_charge s := match s with WitnessIdle => 0 | WitnessBusy _ => 1 end.
Definition witness_cancel s := match s with
 | WitnessIdle => WitnessIdle | WitnessBusy _ => WitnessBusy false end.
Definition witness_start s := match s with
 | WitnessIdle => Some (WitnessBusy true) | WitnessBusy _ => None end.
Definition witness_complete s (result : option witness) :=
 (WitnessIdle, match s with WitnessBusy true => result | _ => None end).

(* An immediate fallback stays under the same owner as map selection. It
   can reuse the selected spans, not the result of a failed verification.
   This assumes the owner keeps map and receipt authority unchanged. *)
Definition committed_block_read (select : option (option nat)) (payload : nat -> option nat) (detach : bool) :=
  match select with
  | None => None
  | Some None => Some 0
  | Some (Some span) => if detach then None else payload span
  end.

Theorem committed_immediate_fallback_matches_locked select payload :
  committed_block_read select payload false =
    match select with None => None | Some None => Some 0 | Some (Some span) => payload span end.
Proof. now destruct select as [[span|]|]. Qed.

Theorem committed_immediate_fallback_does_not_hide_error select payload :
  (select = None \/ exists span, select = Some (Some span) /\ payload span = None) ->
  committed_block_read select payload false = None.
Proof. intros [->|[span [-> H]]]; simpl; auto. Qed.

Theorem witness_cancel_keeps_credit s :
 witness_charge (witness_cancel s) = witness_charge s.
Proof. now destruct s. Qed.

Theorem witness_cancel_cannot_return_credit_or_reply waiting result :
 witness_start (witness_cancel (WitnessBusy waiting)) = None /\
 witness_complete (witness_cancel (WitnessBusy waiting)) result = (WitnessIdle, None).
Proof. auto. Qed.

Definition publish_block h live q w trusted captured :=
 complete_block h (grant_serial q) live (root (requested q)) (admit trusted q w) captured.
Theorem published_block_has_exact_fragments frames_at h live q sent trusted captured refs :
 publish_block h live q (mint frames_at sent) trusted captured=Some refs ->
 q=sent /\ live=root (requested q) /\ Forall (fun n=>captured n=true) refs /\
 refs=[fst (frames_at (frame_location (requested q)));snd (frames_at (frame_location (requested q)))].
Proof.
 unfold publish_block. rewrite complete_block_exact. intros [W [F P]].
 apply canonical_witness_exact in W as [_ [Q [_ R]]].
 apply publish_requires_read_view in P as [L _]. auto.
Qed.
Theorem recalled_block_witness_cannot_publish h q w live trusted captured closed events :
 grant_serial q<=closed ->
 publish_block (run events (recall h closed)) live q w trusted captured=None.
Proof. intro L. unfold publish_block. now apply late_block_refuses. Qed.

(* Each successful capture settles its own receive before the next lookup.
   A lookup error is before the next post and discards all private captures.
   A receive error, including one with no observer, is not that evidence.
   The next block begins with a fresh witness, not saved authorization. *)
Inductive refusal := RefuseBlock | StopReader.
Inductive fill_event :=
 | Settled | LookupInterrupted | PairAbsent | LookupRejected
 | ReceiveNotStarted | ReceiveFailed.
Fixpoint capture_block remaining trace : (refusal + unit)%type :=
 match remaining, trace with
 | 0, _ => inr tt
 | S n, Settled :: tail => capture_block n tail
 | _, (LookupInterrupted | PairAbsent | ReceiveNotStarted) :: _ => inl RefuseBlock
 | _, _ => inl StopReader
 end.
Theorem interrupted_lookup_after_settled_fragment :
 capture_block 2 [Settled; LookupInterrupted] = inl RefuseBlock.
Proof. reflexivity. Qed.
Theorem receive_error_stops_even_after_settled_fragment :
 capture_block 2 [ReceiveFailed] = inl StopReader /\
 capture_block 2 [Settled; ReceiveFailed] = inl StopReader.
Proof. auto. Qed.
(* The device reports EIO for either refusal. A fatal read error also
   closes local admission; the transport errno is diagnostic only. *)
Definition refused_completion (why : refusal) := (5, match why with
 | RefuseBlock => false
 | StopReader => true
 end).
Theorem failed_receive_completes_eio_and_stops :
 (match capture_block 2 [ReceiveFailed] with
  | inl why => Some (refused_completion why)
  | inr _ => None
  end) = Some (5, true).
Proof. reflexivity. Qed.
Theorem receive_not_started_refuses_only_this_block :
 capture_block 2 [ReceiveNotStarted] = inl RefuseBlock /\
 capture_block 2 [Settled; ReceiveNotStarted] = inl RefuseBlock.
Proof. auto. Qed.
Definition finish_capture remaining trace h live q expected captured :=
 match capture_block remaining trace with
 | inl _ => None
 | inr _ => complete_block h (grant_serial q) live (root (requested q)) expected captured
 end.
Theorem interrupted_lookup_cannot_publish h live q expected captured :
 finish_capture 2 [LookupInterrupted] h live q expected captured = None /\
 finish_capture 2 [Settled; LookupInterrupted] h live q expected captured = None.
Proof. auto. Qed.

Theorem checked_pair_absence_refuses_only_this_block h live q expected captured :
 capture_block 2 [PairAbsent] = inl RefuseBlock /\
 capture_block 2 [Settled; PairAbsent] = inl RefuseBlock /\
 finish_capture 2 [PairAbsent] h live q expected captured = None /\
 finish_capture 2 [Settled; PairAbsent] h live q expected captured = None.
Proof. auto. Qed.

Theorem receive_not_started_cannot_publish h live q expected captured :
 finish_capture 2 [ReceiveNotStarted] h live q expected captured = None /\
 finish_capture 2 [Settled; ReceiveNotStarted] h live q expected captured = None.
Proof. auto. Qed.

(* Fixed local fragment indices, not the fixture's volume-wide frame packing.
   With u64 byte-bounded block capacity, the two frame IDs cannot overflow. *)
Theorem block_fragment_bounds n b : b<n -> 4096*n<=18446744073709551615 ->
 2*b < 2*b+1 /\ 2*b+1<18446744073709551615.
Proof. intros. split; lia. Qed.

(* The colocated follower supplies bytes, not authority. The caller has
   already obtained a current pair and witness. Check the exact local grant
   and applied view before reading under the owner lock; independently
   verify the staged fragment against the authoritative reference. *)
Definition local_grant q := Query (requested q) (holder_id q) (incarnation q) (grant_serial q) 0.
Definition stage_from_replica trusted current (local : request)
    q (fragment expected : nat) :=
 if trusted && current && same_request (local_grant q) (local_grant local) && (fragment =? expected)
 then Some fragment else None.
Theorem replica_stages_only_exact_fragment trusted current local q fragment expected copied :
 stage_from_replica trusted current local q fragment expected=Some copied ->
 trusted=true /\ current=true /\ local_grant q=local_grant local /\ copied=expected.
Proof.
 unfold stage_from_replica.
 destruct (trusted && current && same_request (local_grant q) (local_grant local) && (fragment =? expected)) eqn:E;
   [|discriminate].
 intros [= <-]. apply andb_true_iff in E as [E B].
 apply andb_true_iff in E as [E Q]. apply andb_true_iff in E as [T C].
 now rewrite same_request_exact in Q; rewrite Nat.eqb_eq in B.
Qed.

(* One response binds a bounded contiguous range of the original request.
   All privately staged parts must match and the local grant still be open. *)
Definition range_fits first count capacity :=
  (0 <? count) && (count <=? 8) && (count <=? capacity - first).

Theorem admitted_range_is_bounded first count capacity :
  range_fits first count capacity = true ->
  0 < count /\ count <= 8 /\ first + count <= capacity.
Proof.
  unfold range_fits. rewrite !andb_true_iff, Nat.ltb_lt, !Nat.leb_le. lia.
Qed.

Definition range_publish (live exact : bool) count (parts : list nat) :=
  if live && exact && (length parts =? count) then Some parts else None.

Theorem publish_range_exact live exact count parts published :
  range_publish live exact count parts = Some published ->
  live = true /\ exact = true /\ length parts = count /\ parts = published.
Proof.
  unfold range_publish. destruct (live && exact && (length parts =? count)) eqn:E;
    [intros [= <-] | discriminate].
  now rewrite !andb_true_iff, Nat.eqb_eq in E.
Qed.

Theorem late_missing_fragment_keeps_range_private live count parts :
  length parts < count -> range_publish live true count parts = None.
Proof.
  intro H. assert (length parts <> count) as Different by lia.
  unfold range_publish. apply Nat.eqb_neq in Different. now rewrite Different, andb_false_r.
Qed.

Print Assumptions admitted_range_is_bounded.
Print Assumptions publish_range_exact.
Print Assumptions late_missing_fragment_keeps_range_private.

(* The connection authenticates the peer, but carries no earlier authority. *)
Definition stream_reply (authenticated live serving : bool) previous used (q : request)
    fresh exact complete :=
  authenticated && live && serving && (previous <? round q) && (used <? 32) &&
  fresh && exact && complete.

Theorem open_stream_cannot_replace_quorum authenticated live serving previous used q exact complete :
  stream_reply authenticated live serving previous used q false exact complete = false.
Proof. unfold stream_reply. now rewrite !andb_false_r. Qed.

Theorem stream_refuses_replayed_round authenticated live serving used q fresh exact complete :
  stream_reply authenticated live serving (round q) used q fresh exact complete = false.
Proof. unfold stream_reply. now rewrite Nat.ltb_irrefl, !andb_false_r. Qed.

Theorem completed_stream_round_has_live_authority authenticated live serving previous used q fresh exact complete :
  stream_reply authenticated live serving previous used q fresh exact complete = true ->
  live = true /\ serving = true /\ previous < round q /\ used < 32 /\
  fresh = true /\ exact = true /\ complete = true.
Proof. unfold stream_reply. rewrite !andb_true_iff, !Nat.ltb_lt. intuition. Qed.

Print Assumptions open_stream_cannot_replace_quorum.
Print Assumptions stream_refuses_replayed_round.
Print Assumptions completed_stream_round_has_live_authority.
