(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The small native writer grows one contiguous, singly owned extent. A
   checked predecessor and one receipt set select the complete successor. *)
Record File := file {
  logical_size : nat;
  payload : list nat;
  accounted : nat
}.

Definition valid (old : File) :=
  length (payload old) = logical_size old /\ accounted old = logical_size old.

Definition extend (limit : nat) (clean : bool) (old : File)
                  (offset : nat) (added : list nat) : option File :=
  if clean && (offset =? logical_size old) && (0 <? length added) &&
     (logical_size old + length added <=? limit) then
    Some (file (logical_size old + length added)
               (payload old ++ added) (accounted old + length added))
  else None.

Theorem extension_preserves_prefix_and_accounts_bytes limit clean old offset added next :
  valid old -> extend limit clean old offset added = Some next ->
  valid next /\ offset = logical_size old /\ payload next = payload old ++ added /\
  logical_size old < logical_size next /\ logical_size next <= limit.
Proof.
  intros [L A]. unfold extend.
  repeat rewrite andb_assoc.
  destruct clean; simpl; [|discriminate].
  destruct (offset =? logical_size old) eqn:O; simpl; [|discriminate].
  destruct (0 <? length added) eqn:P; simpl; [|discriminate].
  destruct (logical_size old + length added <=? limit) eqn:B; [|discriminate].
  intros H. inversion H; subst. simpl.
  apply Nat.eqb_eq in O. apply Nat.ltb_lt in P. apply Nat.leb_le in B.
  unfold valid. simpl. rewrite app_length. repeat split; try reflexivity; lia.
Qed.

Theorem no_hole_publication limit clean old offset added :
  logical_size old < offset -> extend limit clean old offset added = None.
Proof.
  intros H. unfold extend. assert ((offset =? logical_size old) = false) as E
    by (apply Nat.eqb_neq; lia). rewrite E. destruct clean; reflexivity.
Qed.

Definition choose (verified : bool) (same : File -> File -> bool) (old : File)
                  (planned : option File) (received : File) :=
  match verified, planned with
  | true, Some next => if same next received then received else old
  | _, _ => old
  end.

Theorem selected_size_never_separates_from_verified_data same checked old planned received :
  (forall a b, same a b = true -> a = b) ->
  choose checked same old planned received = old \/
  (checked = true /\ planned = Some received /\ choose checked same old planned received = received).
Proof.
  intros exact. unfold choose. destruct checked; [|auto].
  destruct planned as [next|]; [|auto].
  destruct (same next received) eqn:E; [|auto]. apply exact in E. subst. auto.
Qed.

(* The native exact-EOF operation selects a full root for either flag.
   The proposed successor binds the two timestamps to the extension.
   The reply is the accepted stream prefix after exact readmission, not
   a second file-sync operation. Authenticated readback is an input. *)
Record GrowthView := view { contents : File; mtime : nat; ctime : nat }.

Definition select_growth (limit grain : nat) (clean : bool)
           (old : File) (offset : nat) (stream : list nat) (stamp : nat)
           (verified : bool) (same : GrowthView -> GrowthView -> bool)
           (received : GrowthView) : option (nat * GrowthView) :=
  let added := firstn grain stream in
  match extend limit clean old offset added with
  | Some f =>
      if verified && same (view f stamp stamp) received
      then Some (length added, received) else None
  | None => None
  end.

Theorem full_sync_growth_ack_covers_exact_prefix limit grain clean old offset stream stamp
        verified same received count next :
  valid old -> (forall a b, same a b = true -> a = b) ->
  select_growth limit grain clean old offset stream stamp verified same received = Some (count, next) ->
  verified = true /\ offset = logical_size old /\ valid (contents next) /\
  count = length (firstn grain stream) /\ count <= grain /\
  payload (contents next) = payload old ++ firstn grain stream /\
  mtime next = stamp /\ ctime next = stamp.
Proof.
  intros Hvalid Hexact. unfold select_growth.
  destruct (extend limit clean old offset (firstn grain stream)) as [f|] eqn:Hextend;
    [|discriminate].
  destruct (verified && same (view f stamp stamp) received) eqn:Hchecked; [|discriminate].
  intros H. injection H as Hcount Hnext. subst count next.
  apply andb_true_iff in Hchecked as [Hverified Hsame].
  apply Hexact in Hsame. subst received.
  pose proof (extension_preserves_prefix_and_accounts_bytes _ _ _ _ _ _ Hvalid Hextend)
    as [Hv [Ho [Hp _]]].
  simpl. split; [exact Hverified|]. split; [exact Ho|]. split; [exact Hv|].
  split; [reflexivity|]. split; [rewrite firstn_length; apply Nat.le_min_l|auto].
Qed.

Theorem failed_growth_readback_does_not_acknowledge limit grain clean old offset stream stamp same received :
  select_growth limit grain clean old offset stream stamp false same received = None.
Proof. unfold select_growth. destruct (extend _ _ _ _ _); reflexivity. Qed.

Print Assumptions extension_preserves_prefix_and_accounts_bytes.
Print Assumptions no_hole_publication.
Print Assumptions selected_size_never_separates_from_verified_data.
Print Assumptions full_sync_growth_ack_covers_exact_prefix.
Print Assumptions failed_growth_readback_does_not_acknowledge.
