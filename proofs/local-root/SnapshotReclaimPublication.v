(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Lists.List.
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
