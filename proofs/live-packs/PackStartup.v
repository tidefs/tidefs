(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.

(* The launcher prepares this worker dormant. Only the serving callback can
   release it; a startup refusal stops and joins the unreleased worker. The
   kernel's START_DEV result and release/acquire handoff are assumptions. *)
Inductive carrier := Starting | Serving | Refused.
Inductive gate := Waiting | Released | Closed.
Definition observe (c : carrier) (g : gate) : gate :=
  match g, c with
  | Waiting, Serving => Released
  | Waiting, Refused => Closed
  | _, _ => g
  end.
Definition can_stage g := match g with Released => true | _ => false end.

Theorem no_effect_before_serving : can_stage (observe Starting Waiting) = false.
Proof. reflexivity. Qed.

Theorem refused_attach_cannot_stage_or_mirror c :
  can_stage (observe c (observe Refused Waiting)) = false.
Proof. destruct c; reflexivity. Qed.

Theorem admitted_attach_releases_the_worker :
  can_stage (observe Serving Waiting) = true.
Proof. reflexivity. Qed.

(* An observation comes from the locked directory descriptor. Kernel quota
   enforcement and operator custody after admission are not modeled here. *)
Definition quota_admission identity_ok (ceilings observed : option (nat * nat)) :=
  identity_ok &&
    match ceilings, observed with
    | None, _ => true
    | Some (project_max, group_max), Some (project, group) =>
        (0 <? project) && (0 <? group) &&
        (project <=? project_max) && (group <=? group_max)
    | Some _, None => false
    end.

Theorem strict_admission_needs_both_observed_hard_limits identity ceilings observed :
  quota_admission identity (Some ceilings) observed = true ->
  identity = true /\ exists project group, observed = Some (project, group) /\
    0 < project <= fst ceilings /\ 0 < group <= snd ceilings.
Proof.
  destruct ceilings as [pmax gmax], observed as [[p g]|]; unfold quota_admission.
  - intros H. apply andb_true_iff in H as [I H].
    apply andb_true_iff in H as [H Gmax].
    apply andb_true_iff in H as [H Pmax].
    apply andb_true_iff in H as [P G].
    apply Nat.ltb_lt in P, G. apply Nat.leb_le in Pmax, Gmax.
    split; [exact I | exists p, g; simpl; tauto].
  - now rewrite andb_false_r.
Qed.

Theorem rejected_hard_quota_cannot_release_worker identity ceilings observed c :
  quota_admission identity (Some ceilings) observed = false ->
  can_stage (observe c (observe
    (if quota_admission identity (Some ceilings) observed then Starting else Refused)
    Waiting)) = false.
Proof. intros ->. apply refused_attach_cannot_stage_or_mirror. Qed.

Print Assumptions strict_admission_needs_both_observed_hard_limits.
Print Assumptions rejected_hard_quota_cannot_release_worker.

(* Equality represents the exact bytes for the same Pool, volume and
   quota IDs. A read or decoding error never becomes an absent marker. *)
Inductive owner_observation := Absent | Matching | Different | Unreadable.

Definition quota_owner_admission required observed :=
  match observed with
  | Absent => negb required
  | Matching => true
  | Different | Unreadable => false
  end.

Theorem required_quota_owner_matches observed :
  quota_owner_admission true observed = true -> observed = Matching.
Proof. destruct observed; simpl; congruence. Qed.

Theorem omitting_requirement_does_not_bypass_a_different_owner c :
  can_stage (observe c (observe
    (if quota_owner_admission false Different then Starting else Refused)
    Waiting)) = false.
Proof. apply refused_attach_cannot_stage_or_mirror. Qed.

Print Assumptions required_quota_owner_matches.
Print Assumptions omitting_requirement_does_not_bypass_a_different_owner.

(* An unmarked admission pins absence just as a marked admission pins
   the exact bytes. Unreadable state never acts as absence. *)
Definition same_quota_owner admitted observed :=
  match admitted, observed with
  | Absent, Absent | Matching, Matching => true
  | _, _ => false
  end.

Theorem unmarked_admission_refuses_a_new_owner observed :
  same_quota_owner Absent observed = true -> observed = Absent.
Proof. destruct observed; simpl; congruence. Qed.

Print Assumptions unmarked_admission_refuses_a_new_owner.

(* The directory can retain its original quota identity while the
   anonymous inode has moved to a different group or project. Check the
   staged descriptor again after sync. Observations do not freeze metadata. *)
Definition quota_allows_link directory_ok inode_ok := directory_ok && inode_ok.

Theorem pack_link_requires_both_quota_identities directory_ok inode_ok :
  quota_allows_link directory_ok inode_ok = true ->
  directory_ok = true /\ inode_ok = true.
Proof. apply andb_true_iff. Qed.

Print Assumptions pack_link_requires_both_quota_identities.

(* The same locked filesystem observation supplies the block and inode
   limits. An omitted inode ceiling keeps block-only admission unchanged. *)
Definition pack_limit_admission identity blocks block_observed inodes inode_observed :=
  quota_admission identity blocks block_observed &&
  quota_admission true inodes inode_observed.

Theorem no_inode_options_preserve_block_only identity blocks block_observed inode_observed :
  pack_limit_admission identity blocks block_observed None inode_observed =
  quota_admission identity blocks block_observed.
Proof. unfold pack_limit_admission; simpl; apply andb_true_r. Qed.

Theorem configured_inode_ceiling_requires_both_observed_limits
    identity blocks block_observed inodes inode_observed :
  pack_limit_admission identity blocks block_observed (Some inodes) inode_observed = true ->
  exists project group, inode_observed = Some (project, group) /\
    0 < project <= fst inodes /\ 0 < group <= snd inodes.
Proof.
  unfold pack_limit_admission. intros H. apply andb_true_iff in H as [_ H].
  apply strict_admission_needs_both_observed_hard_limits in H. tauto.
Qed.

Theorem missing_inode_limit_prevents_link identity blocks observed pmax gmax :
  quota_allows_link (pack_limit_admission identity blocks observed (Some (pmax, gmax)) None) true = false.
Proof. unfold quota_allows_link, pack_limit_admission.
  now destruct (quota_admission identity blocks observed).
Qed.

Print Assumptions no_inode_options_preserve_block_only.
Print Assumptions configured_inode_ceiling_requires_both_observed_limits.
Print Assumptions missing_inode_limit_prevents_link.

(* Count the exact selected frame rows before copying them. The carrier keeps
   the member on a refusal. Plans and installed maps are separate captures;
   transient buffers, the selected catalog and allocator overhead are excluded. *)
Definition pack_map_fits count limit := count <=? limit.

Theorem admitted_map_respects_row_limit count limit :
  pack_map_fits count limit = true -> count <= limit.
Proof. apply Nat.leb_le. Qed.

Theorem oversized_map_cannot_stage count limit g :
  limit < count -> (pack_map_fits count limit && can_stage g) = false.
Proof. intros H. unfold pack_map_fits. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Redirect "pack_map_rows" Eval vm_compute in "count <= limit".
Print Assumptions admitted_map_respects_row_limit.
Print Assumptions oversized_map_cannot_stage.
