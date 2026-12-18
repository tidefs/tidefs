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

(* The recovered plan must refer to the exact admitted typed snapshot. A
   full history turn never authorizes selecting the pending deletion itself. *)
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
