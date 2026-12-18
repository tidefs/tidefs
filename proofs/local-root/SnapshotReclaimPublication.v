(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool Lists.List.
Import ListNotations.

Section SnapshotReclaimPublication.
Context {Key : Type}.
Definition may_omit (candidates protected : list Key) (key : Key) :=
  In key candidates /\ ~ In key protected.

(* Queue publication is preparation, not selection. Protected is the set
   reached by the selected live and retained roots at omission time. *)
Theorem prepared_queue_preserves_predecessor released other nominated key :
  In key released -> ~ may_omit nominated (released ++ other) key.
Proof. unfold may_omit. intros Hin [_ Hnot]. apply Hnot. apply in_or_app. now left. Qed.

Theorem successor_preserves_retained shared live nominated key :
  In key shared -> ~ may_omit nominated (live ++ shared) key.
Proof. unfold may_omit. intros Hin [_ Hnot]. apply Hnot. apply in_or_app. now right. Qed.

Theorem selected_release_makes_nominated_last_edge_eligible released already live key :
  In key released -> ~ In key live -> may_omit (released ++ already) live key.
Proof. unfold may_omit. intros Hin Hnot. split; [apply in_or_app; now left | exact Hnot]. Qed.
(* An unreadable released manifest contributes no candidates. An unreadable
   surviving manifest does not authorize selection of the deletion at all. *)
Definition release_candidates (survivors_verified : bool)
    (released : option (list Key)) (prior : list Key) : option (list Key) :=
  if survivors_verified then
    Some (match released with Some ks => ks ++ prior | None => prior end)
  else None.

Theorem unknown_survivor_blocks_selection released prior :
  release_candidates false released prior = None.
Proof. reflexivity. Qed.

(* One mirror deletion can read any other retained manifest, even one
   selected for a later deletion. Check the original set before selecting. *)
Definition mirror_prune_preflight (retained : list bool) :=
  forallb (fun readable => readable) retained.

Theorem mirror_prune_requires_every_retained_manifest retained :
  mirror_prune_preflight retained = true -> ~ In false retained.
Proof.
  unfold mirror_prune_preflight. rewrite forallb_forall.
  intros Verified Unreadable. specialize (Verified false Unreadable). discriminate.
Qed.

(* Inspection and the recovered writer both check the other roots. *)
Definition mirror_destroy_admitted target_verified inspected recovered :=
  andb target_verified (andb (mirror_prune_preflight inspected) (mirror_prune_preflight recovered)).

Theorem mirror_destroy_requires_readable_retained_manifests target inspected recovered :
  mirror_destroy_admitted target inspected recovered = true ->
  ~ In false inspected /\ ~ In false recovered.
Proof.
  unfold mirror_destroy_admitted. rewrite !andb_true_iff.
  intros [_ [Preflight Recovered]]. split; now apply mirror_prune_requires_every_retained_manifest.
Qed.

Theorem deferred_release_adds_no_omissions prior protected next key :
  release_candidates true None prior = Some next ->
  may_omit next protected key -> may_omit prior protected key.
Proof. cbn. intros H. now inversion H. Qed.
End SnapshotReclaimPublication.

Print Assumptions mirror_prune_requires_every_retained_manifest.
Print Assumptions mirror_destroy_requires_readable_retained_manifests.

(* The recovered plan must refer to the exact admitted typed volume or
   snapshot. A full history turn never selects the pending deletion. *)
Definition exact_exported_destroy admitted (observed : option nat) bounded :=
  match observed with
  | Some reference => (Nat.eqb admitted reference) && bounded
  | None => false
  end.

Definition exported_destroy_turn claim overflow admitted observed bounded :=
  claim && overflow && exact_exported_destroy admitted observed bounded.

Definition exported_destroy_selected claim overflow admitted before after
    bounded_before bounded_after settled selected :=
  claim && exact_exported_destroy admitted before bounded_before &&
  exact_exported_destroy admitted after bounded_after && selected &&
  (negb overflow || settled).

Theorem exported_destroy_turn_requires_exact_bounded_plan claim overflow admitted before bounded :
  exported_destroy_turn claim overflow admitted before bounded = true ->
  claim = true /\ overflow = true /\ before = Some admitted /\ bounded = true.
Proof.
  unfold exported_destroy_turn, exact_exported_destroy.
  destruct before as [reference|]; [|now rewrite andb_false_r].
  rewrite !andb_true_iff. intros [[Claim Overflow] [Same Bounded]].
  apply Nat.eqb_eq in Same. now subst.
Qed.

Theorem failed_exported_destroy_turn_does_not_select claim overflow admitted before after
    bounded_before bounded_after selected :
  exported_destroy_turn claim overflow admitted before bounded_before = true ->
  exported_destroy_selected claim overflow admitted before after bounded_before bounded_after
    false selected = false.
Proof.
  intro Due. apply exported_destroy_turn_requires_exact_bounded_plan in Due as [_ [Overflow _]].
  unfold exported_destroy_selected. rewrite Overflow. now rewrite andb_false_r.
Qed.

Theorem exported_destroy_requires_the_same_post_turn_plan claim overflow admitted before after
    bounded_before bounded_after settled selected :
  exported_destroy_selected claim overflow admitted before after bounded_before bounded_after
    settled selected = true ->
  after = Some admitted /\ bounded_after = true /\ selected = true.
Proof.
  unfold exported_destroy_selected, exact_exported_destroy.
  destruct after as [reference|]; [|now repeat rewrite andb_false_r].
  rewrite !andb_true_iff. intros [[[_ [Same Bounded]] Selected] _].
  apply Nat.eqb_eq in Same. now subst.
Qed.

Print Assumptions exported_destroy_turn_requires_exact_bounded_plan.
Print Assumptions failed_exported_destroy_turn_does_not_select.
Print Assumptions exported_destroy_requires_the_same_post_turn_plan.

Section ExportedVolumeDestroy.
Context {Key : Type}.

(* Charge the whole release, including every bounded plan row. The count
   comes from the existing reachability walk and each physical selection
   must still enforce the ordinary append and reserve checks. *)
Definition funded_release_plans pending needed limit : bool :=
  (pending <? limit) && (needed <=? limit - pending).

Theorem release_plan_slots_cover_all_chunks pending needed limit :
  funded_release_plans pending needed limit = true ->
  pending < limit /\ needed <= limit - pending.
Proof.
  unfold funded_release_plans. rewrite andb_true_iff, Nat.ltb_lt, Nat.leb_le.
  exact (fun H => H).
Qed.

(* Retirement alone retains the predecessor's links; only selection makes
   the uniquely owned candidates eligible. Surviving roots remain protected
   at either cut. The existing publisher and reclaim walk supply this model's
   selection bit and prove which keys are protected on media. *)
Definition destroy_protection (selected : bool) (target survivors : list Key) :=
  if selected then survivors else target ++ survivors.

Theorem before_exported_destroy_selection_preserves_volume target survivors nominated key :
  In key target -> ~ may_omit nominated (destroy_protection false target survivors) key.
Proof. apply prepared_queue_preserves_predecessor. Qed.

Theorem exported_destroy_never_reclaims_a_surviving_key selected target survivors nominated key :
  In key survivors -> ~ may_omit nominated (destroy_protection selected target survivors) key.
Proof.
  destruct selected; [unfold may_omit; cbn; intuition|apply successor_preserves_retained].
Qed.
End ExportedVolumeDestroy.

Print Assumptions release_plan_slots_cover_all_chunks.
Print Assumptions before_exported_destroy_selection_preserves_volume.
Print Assumptions exported_destroy_never_reclaims_a_surviving_key.

Module ExportedCloneDelete.
(* A deletion is scoped to the exact clone and snapshot it was derived
   from. The history turn retains both. The selected deletion can omit
   clone-only keys but never keys still shared with that snapshot. *)
Definition exact (admitted : nat * nat) (observed : option (nat * nat)) :=
  match observed with
  | Some (clone, snapshot) =>
      Nat.eqb (fst admitted) clone && Nat.eqb (snd admitted) snapshot
  | None => false
  end.

Theorem exact_clone_and_snapshot admitted observed :
  exact admitted observed = true -> observed = Some admitted.
Proof.
  destruct admitted as [a b], observed as [[c d]|]; cbn; try discriminate.
  rewrite andb_true_iff, !Nat.eqb_eq. intros [-> ->]. reflexivity.
Qed.

Definition select claimed overflow admitted before after settled :=
  claimed && exact admitted before && exact admitted after && (negb overflow || settled).

Theorem selecting_clone_deletion_keeps_the_admitted_lineage claimed overflow admitted before after settled :
  select claimed overflow admitted before after settled = true ->
  before = Some admitted /\ after = Some admitted.
Proof.
  unfold select. rewrite !andb_true_iff. intros [[[_ Before] After] _].
  split; now apply exact_clone_and_snapshot.
Qed.

Theorem released_clone_cannot_reclaim_a_shared_key {Key : Type}
    selected (clone snapshot nominated : list Key) key :
  In key snapshot -> ~ may_omit nominated (destroy_protection selected clone snapshot) key.
Proof. apply exported_destroy_never_reclaims_a_surviving_key. Qed.
Print Assumptions selecting_clone_deletion_keeps_the_admitted_lineage.
Print Assumptions released_clone_cannot_reclaim_a_shared_key.
End ExportedCloneDelete.

Section BoundedOnlineRelease.
Context {Key : Type}.

(* Admit the same funded cursor path for a complete online mirror even
   when nothing is reserved for a file. The owner supplies a complete
   protection walk, exact per-member quote and selected cursor. *)
Definition funded_online_release singleton complete_mirror online has_grant :=
  singleton || (complete_mirror && (online || has_grant)).

Lemma ungranted_mirror_adds_no_reopen_authority complete_mirror :
  funded_online_release false complete_mirror false false = false.
Proof. unfold funded_online_release. now destruct complete_mirror. Qed.

Definition select_cursor (current proposed : nat)
    bounded eligible funded settled :=
  if bounded && eligible && funded && settled then proposed else current.

Lemma unfunded_cursor_keeps_its_nomination current proposed bounded eligible settled :
  select_cursor current proposed bounded eligible false settled = current.
Proof. unfold select_cursor. now destruct bounded, eligible. Qed.

Lemma funded_online_mirror_preserves_reader_and_root
    bounded funded settled (nominated roots held : list Key) key :
  In key roots \/ In key held ->
  ~ (bounded && funded_online_release false true true false && funded && settled = true
     /\ may_omit nominated (roots ++ held) key).
Proof. intros Hin [_ [_ Habsent]]. apply Habsent. now apply in_or_app. Qed.
End BoundedOnlineRelease.

Print Assumptions ungranted_mirror_adds_no_reopen_authority.
Print Assumptions unfunded_cursor_keeps_its_nomination.
Print Assumptions funded_online_mirror_preserves_reader_and_root.

(* The serving owner permits the same exact release plan to drive a history
   turn only on a complete mirror, while quiescent and without held credit. *)
Definition mounted_volume_destroy_turn mirror quiet due admitted observed bounded :=
  mirror && quiet && exported_destroy_turn true due admitted observed bounded.

Theorem mounted_volume_destroy_turn_requires_exact_release
    mirror quiet due admitted observed bounded :
  mounted_volume_destroy_turn mirror quiet due admitted observed bounded = true ->
  mirror = true /\ quiet = true /\ due = true /\ observed = Some admitted /\ bounded = true.
Proof.
  unfold mounted_volume_destroy_turn, exported_destroy_turn, exact_exported_destroy.
  destruct observed as [identity|]; try now repeat rewrite andb_false_r.
  repeat rewrite andb_true_iff. rewrite Nat.eqb_eq. intros. intuition congruence.
Qed.

Theorem mounted_volume_destroy_rejects_replaced_victim
    admitted before after bounded_before bounded_after settled selected :
  after <> Some admitted ->
  exported_destroy_selected true true admitted before after bounded_before bounded_after settled selected = false.
Proof.
  unfold exported_destroy_selected, exact_exported_destroy.
  destruct after as [identity|]; try now repeat rewrite andb_false_r.
  destruct (admitted =? identity) eqn:Match.
  - apply Nat.eqb_eq in Match. subst. congruence.
  - now repeat rewrite andb_false_r.
Qed.

Print Assumptions mounted_volume_destroy_turn_requires_exact_release.
Print Assumptions mounted_volume_destroy_rejects_replaced_victim.
