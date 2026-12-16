(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.
(* A key denotes the complete return (including certificate and recall round).
   Events are committed apply events, not calls, flushes or failed proposals.
   Eviction may lose an ACK but can never manufacture one. *)
Inductive event := Unrelated | Close (round:nat) | Returned (key slot:nat).
Definition receipt := (nat*nat)%type.
Definition apply cap (h:list receipt) e := match e with
 | Returned k i => firstn cap ((k,i)::h) | _=>h end.
Fixpoint cache cap es := match es with []=>[] | e::older=>apply cap (cache cap older) e end.
Definition lookup key (h:list receipt) := find (fun r=>fst r =? key) h.
Lemma firstn_old {A} n (xs:list A) x : In x (firstn n xs) -> In x xs.
Proof. revert xs. induction n; intros [|y ys]; simpl; intuition auto. Qed.
Lemma retained_was_committed cap es k i : In (k,i) (cache cap es) -> In (Returned k i) es.
Proof. induction es as [|e es IH]; simpl; [tauto|]. destruct e; simpl.
 - intro H. right; now apply IH.
 - intro H. right; now apply IH.
 - intro H. apply firstn_old in H as [E|H].
   + injection E as -> ->; now left.
   + right; now apply IH. Qed.
Theorem ack_requires_exact_release cap es k r : lookup k (cache cap es)=Some r ->
 fst r=k /\ In (Returned k (snd r)) es.
Proof. unfold lookup. intro H. apply find_some in H as [I E]. apply Nat.eqb_eq in E.
 destruct r; simpl in *; subst. split;auto. eapply retained_was_committed; eauto. Qed.
Theorem closing_does_not_ack cap es k round : lookup k (cache cap (Close round::es))=lookup k (cache cap es).
Proof. reflexivity. Qed.

(* A saved drain may be carried forward within the same holder and grant.
   This prepares a new return only; the log still decides its release. *)
Definition renew_drain saved same_scope same_grant old_round new_round old_term new_term old_cfg new_cfg :=
  saved && same_scope && same_grant && (old_round <? new_round) &&
  (old_term <=? new_term) && (old_cfg <=? new_cfg).

Theorem renewed_drain_is_monotone saved same_scope same_grant a b t u c d :
  renew_drain saved same_scope same_grant a b t u c d = true ->
  saved = true /\ same_scope = true /\ same_grant = true /\ a < b /\ t <= u /\ c <= d.
Proof. unfold renew_drain. rewrite !andb_true_iff, Nat.ltb_lt, !Nat.leb_le. tauto. Qed.
Print Assumptions renewed_drain_is_monotone.

(* Histories here are newest first. Assume a replica has applied an initial
   segment of the committed history. Its FIFO may be older than the leader's;
   a hit still names an actual release in the complete committed history. *)
Theorem replica_receipt_has_committed_slot cap applied newer k i :
 lookup k (cache cap applied)=Some (k,i) -> In (Returned k i) (newer++applied).
Proof. intro H. apply in_or_app; right. exact (proj2 (ack_requires_exact_release _ _ _ _ H)). Qed.
Theorem retained_receipts_agree cap applied newer k i j :
 (forall a b, In (Returned k a) (newer++applied) -> In (Returned k b) (newer++applied) -> a=b) ->
 lookup k (cache cap applied)=Some (k,i) -> lookup k (cache cap (newer++applied))=Some (k,j) -> i=j.
Proof. intros unique A B. apply unique.
 - now apply (replica_receipt_has_committed_slot cap).
 - exact (proj2 (ack_requires_exact_release _ _ _ _ B)). Qed.

(* Only committed returns occupy slots. Replaying a history reconstructs
   exactly its newest [cap] receipts, regardless of intervening close events. *)
Fixpoint release_entries es : list receipt := match es with
 | [] => [] | Returned k i :: rest => (k,i)::release_entries rest
 | _ :: rest => release_entries rest end.
Theorem replay_exact_receipt_window cap es : cache cap es = firstn cap (release_entries es).
Proof.
 induction es as [|e es IH]; [symmetry; apply firstn_nil|].
 destruct e as [|round|key slot]; cbn [cache apply release_entries]; try exact IH.
 rewrite IH. destruct cap as [|n]; [reflexivity|].
 change ((key,slot) :: firstn n (firstn (S n) (release_entries es)) =
         (key,slot) :: firstn n (release_entries es)).
 now rewrite firstn_firstn, Nat.min_l by auto.
Qed.

(* Reissuing the TLS leaf does not rebind the enrolled row or the checkpoint.
   These are predicates on exact evidence. The client checkpoint authenticates
   the original leaf, key, scope and grant; TLS cannot stand in for local drain.
   A new round can only refresh an already-closing row through fresh quorum.
   The current committed recall and release decision remain independent gates. *)
Definition reissue_can_refresh (same_holder live_direct same_scope_grant closing quorum : bool) :=
  same_holder && live_direct && same_scope_grant && closing && quorum.

Theorem reissued_return_cannot_start_recall holder live exact quorum :
  reissue_can_refresh holder live exact false quorum = false.
Proof. unfold reissue_can_refresh. now rewrite andb_false_r. Qed.

(* The dedicated stopped-ublk request can start a recall for the exact
   writer on the sealed block roster after the original enrollment expires.
   The operator's local arm is evidence at the client, not remote attestation.
   Recall does not remove a row. A return still needs a saved, exact drain
   and a committed release. The common ASK and POLL rules are unchanged. *)
Definition stopped_reissue_can_recall same_holder live_direct expired same_roster exact_writer quorum :=
  same_holder && live_direct && expired && same_roster && exact_writer && quorum.

Theorem stopped_reissue_requires_expired_exact_writer holder live expired roster writer q :
  stopped_reissue_can_recall holder live expired roster writer q = true ->
  holder = true /\ live = true /\ expired = true /\ roster = true /\ writer = true /\ q = true.
Proof. unfold stopped_reissue_can_recall. now rewrite !andb_true_iff; intuition. Qed.

Definition stopped_reissue_can_checkpoint arm recall := arm && recall.

Theorem stopped_reissue_needs_local_arm_to_checkpoint recall :
  stopped_reissue_can_checkpoint false recall = false.
Proof. reflexivity. Qed.

Definition reissue_can_release (same_holder live_direct saved exact_current committed : bool) :=
  same_holder && live_direct && saved && exact_current && committed.

Theorem reissued_release_still_needs_saved_drain_exact_round_and_commit holder live saved current committed :
  reissue_can_release holder live saved current committed = true ->
  holder = true /\ live = true /\ saved = true /\ current = true /\ committed = true.
Proof. unfold reissue_can_release. now rewrite !andb_true_iff; intuition. Qed.

(* The recovered leaf is only evidence in release/recall-refresh/routing.
   It is not a substitute for an exact grant-path leaf. *)
Definition reissue_may_acquire (exact_enrolled_leaf : bool) := exact_enrolled_leaf.

Theorem reissue_does_not_authorize_acquisition : reissue_may_acquire false = false.
Proof. reflexivity. Qed.

(* The offline frame-source return profile preserves the requested subject
   and key, but has no server authority. Distinct from authority to return:
   proof of possession, current TLS and the saved drain are still needed. *)
Definition frame_source_return_usage := (true, false).

Theorem frame_source_return_profile_is_client_only :
  fst frame_source_return_usage = true /\ snd frame_source_return_usage = false.
Proof. now split. Qed.

(* Reader recovery has its own exact row. Releasing it must not remove the
   source or a different reader, even if they shared the same bound view. *)
Definition release_one serial (grants : list nat) :=
  filter (fun other => negb (other =? serial)) grants.

Theorem reissued_reader_return_preserves_other_grants serial other grants :
  other <> serial -> In other grants -> In other (release_one serial grants).
Proof.
  intros distinct present. apply filter_In. split; [exact present|].
  apply negb_true_iff, Nat.eqb_neq. exact distinct.
Qed.
