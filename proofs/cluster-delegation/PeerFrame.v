(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.
(* One consumed endpoint per role, one fixed transcript. sid abstracts the
   identity of an authenticated exporter session AND both setup descriptors;
   equality assumes correct TLS, AEAD and digest verification. A trusted sink
   emits Ready only after its successful post. An ambiguous post emits none.
   Failed connections have no restart transition on this endpoint. *)
Inductive event := PostRecv | Ready (sid:nat) | PostSend (sid:nat) | Timeout.
Record state := St { posted:bool; ready:bool; sends:nat }.
Definition apply sid s e := match e with
 | PostRecv => St true (ready s) (sends s)
 | Ready got => if (got =? sid) && posted s then St true true (sends s) else s
 | PostSend got => if (got =? sid) && ready s && (sends s =? 0) then St (posted s) true 1 else s
 | Timeout => s end.
Definition safe s := (ready s=true -> posted s=true) /\
 (0<sends s -> ready s=true) /\ sends s<=1.
Lemma preserves sid s e : safe s -> safe (apply sid s e).
Proof. destruct s as [p r n],e; unfold apply,safe; simpl; try destruct (_ && _ && _) eqn:E;
 try destruct (_ && _) eqn:C; simpl; intros (H & I & J); repeat split; auto; try lia.
 all: repeat match goal with X: (_ && _)%bool = true |- _ => apply andb_true_iff in X as [? ?] end; auto.
Qed.
Theorem send_at_most_once_after_post sid events :
 safe (fold_left (apply sid) events (St false false 0)).
Proof. assert (forall es s, safe s -> safe (fold_left (apply sid) es s)) as H.
 { induction es; simpl; auto. intros. apply IHes,preserves; assumption. }
 apply H. unfold safe; simpl; intuition lia. Qed.
Theorem wrong_ready_does_not_authorize sid other s : other<>sid ->
 apply sid s (Ready other)=s.
Proof. intros N. apply Nat.eqb_neq in N. unfold apply. rewrite N; reflexivity. Qed.

(* The same checked route can be tried once more on a definitely idle QP
   after a network-unreachable error. This transition precedes every post
   and does not change the transcript, provider endpoint, or deadline. *)
Inductive route_result := Connected | NetworkUnreachable | RouteRefused.
Definition retry_route still_init before_deadline result :=
 match result with
 | NetworkUnreachable => still_init && before_deadline
 | _ => false
 end.
Definition route_connected still_init before_deadline result second :=
 match result with
 | Connected => true
 | _ => retry_route still_init before_deadline result &&
        match second with Connected => true | _ => false end
 end.

Theorem route_retry_requires_idle_and_live still_init before_deadline result :
 retry_route still_init before_deadline result = true ->
 still_init = true /\ before_deadline = true /\ result = NetworkUnreachable.
Proof.
 destruct result; simpl; try discriminate.
 intros H. apply andb_true_iff in H as [I D]. auto.
Qed.

Theorem no_receive_without_a_connected_route still_init before_deadline result second :
 route_connected still_init before_deadline result second = true ->
 result = Connected \/ (second = Connected /\ retry_route still_init before_deadline result = true).
Proof.
 destruct result; [now left| |discriminate].
 unfold route_connected. destruct second; rewrite andb_true_iff; intros [R C];
   try discriminate; now right.
Qed.

Print Assumptions route_retry_requires_idle_and_live.
Print Assumptions no_receive_without_a_connected_route.
Print Assumptions send_at_most_once_after_post.

(* A slot is local to the selected port and must fit the address vector.
   A selected slot is not authority: the pair and bound still gate posting. *)
Definition gid_at (table : list (option nat)) index :=
  match nth_error table index with Some slot => slot | None => None end.
Definition gid_slot_matches table expected index :=
  (index <? 256) &&
  match gid_at table index with Some gid => gid =? expected | None => false end.
Definition peer_can_connect pair_live transcript_live expected chosen before now :=
  pair_live && transcript_live && gid_slot_matches before expected chosen &&
  gid_slot_matches now expected chosen.

Theorem peer_connect_requires_exact_local_gid pair_live transcript_live expected chosen before now :
  peer_can_connect pair_live transcript_live expected chosen before now = true ->
  pair_live = true /\ transcript_live = true /\ chosen < 256 /\
  gid_at before chosen = Some expected /\ gid_at now chosen = Some expected.
Proof.
  unfold peer_can_connect. repeat rewrite andb_true_iff.
  intros [[[P T] O] N]. unfold gid_slot_matches in O, N.
  apply andb_true_iff in O as [I O]. apply andb_true_iff in N as [_ N].
  destruct (gid_at before chosen), (gid_at now chosen); try discriminate.
  apply Nat.ltb_lt in I. apply Nat.eqb_eq in O, N. now subst.
Qed.

Print Assumptions peer_connect_requires_exact_local_gid.
