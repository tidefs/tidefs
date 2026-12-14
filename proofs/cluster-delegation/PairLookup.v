(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool List.
Require Import Holder.
(* One pool and dataset, one post-barrier snapshot. A key, root or certificate
   is an abstract identity. Each lookup is independently authenticated. *)
Record reader_id := Reader { who:nat; incarnation:nat }.
Record entry := Entry { leaf:nat; serial_no:nat; view:nat; root:nat; open_read:bool }.
Definition snapshot := reader_id -> option entry.
Inductive side := Source | Sink.
Definition compatible a x b y := open_read x && open_read y && negb (who a =? who b)
 && negb (leaf x =? leaf y) && (root x =? root y).
Definition lookup (t:snapshot) a b cert g idx digest role :=
 match t a,t b with
 | Some x,Some y => if (cert =? leaf x) && (g =? serial_no x) && (idx =? view x) &&
      (digest =? root x) && compatible a x b y then
      Some (match role with Source => ((a,x),(b,y)) | Sink => ((b,y),(a,x)) end)
      else None
 | _,_ => None end.
Lemma compatible_swap a x b y : compatible a x b y=compatible b y a x.
Proof. unfold compatible. rewrite (Nat.eqb_sym (who a)), (Nat.eqb_sym (leaf x)), (Nat.eqb_sym (root x)).
 destruct (open_read x),(open_read y); reflexivity. Qed.
Theorem reciprocal_pair t a b cert g idx digest p : lookup t a b cert g idx digest Source=Some p ->
 exists x y,t a=Some x /\ t b=Some y /\ p=((a,x),(b,y)) /\ cert=leaf x /\ g=serial_no x /\ idx=view x /\ digest=root x /\
 compatible a x b y=true /\ lookup t b a (leaf y) (serial_no y) (view y) (root y) Sink=Some p.
Proof. unfold lookup. destruct (t a) as [x|] eqn:A; try discriminate.
 destruct (t b) as [y|] eqn:B; try discriminate. destruct (_ && compatible _ _ _ _) eqn:E; try discriminate.
 intros [= <-]. rewrite !andb_true_iff,!Nat.eqb_eq in E. destruct E as [[[[C G] V] D] K]. exists x,y. rewrite !Nat.eqb_refl. simpl. repeat split; auto.
 rewrite <- (compatible_swap a x b y), K. reflexivity. Qed.
Theorem closed_peer_not_discoverable t a b cert g idx digest role y : t b=Some y -> open_read y=false ->
 lookup t a b cert g idx digest role=None.
Proof. intros B C. unfold lookup,compatible. rewrite B. destruct (t a) as [x|]; [|reflexivity].
 rewrite C. destruct (open_read x); simpl; rewrite andb_false_r; reflexivity. Qed.
(* Endpoint setup consumes the saved serial through the existing holder gate,
   not a synthetic Offer. A delayed discovery cannot change a returned gate. *)
Theorem retired_pair_endpoint_refuses t a b cert g idx digest p h es id :
 lookup t a b cert g idx digest Source=Some p -> can_return h g=true ->
 begin_use (run es h) (serial_no (snd (fst p))) Read id=None.
Proof. intros L R. apply reciprocal_pair in L as (x & y & _ & _ & -> & _ & -> & _).
 simpl. apply (no_resurrection h (serial_no x)); auto. Qed.

(* Each attempt is a fresh, correlated round to one configured voter. A
   complete validated answer belongs to one post-barrier snapshot. Pins and
   cryptographic verification are assumptions here. A terminal refusal is not
   a grant; only an interrupted round advances to the next attempt. *)
Inductive probe := Interrupted | Terminal | Validated (t:snapshot).
(* Outer None is an unknown outcome; Some None is a checked negative.
   Once a snapshot answers, even negatively, later attempts are not read. *)
Fixpoint observe_pair attempts a b cert g idx digest role := match attempts with
 | nil => None
 | cons Interrupted more => observe_pair more a b cert g idx digest role
 | cons Terminal _ => None
 | cons (Validated t) _ => Some (lookup t a b cert g idx digest role) end.
Theorem checked_decision_witness attempts a b cert g idx digest role answer :
 observe_pair attempts a b cert g idx digest role = Some answer ->
 exists t, In (Validated t) attempts /\ lookup t a b cert g idx digest role = answer.
Proof. induction attempts as [|r more IH]; simpl; [discriminate|].
 destruct r; simpl; [|discriminate|].
 - intro L. destruct (IH L) as (t & I & E). exists t. tauto.
 - intros [= <-]. exists t. tauto. Qed.
Theorem no_validated_round_no_decision attempts a b cert g idx digest role :
 (forall t, ~ In (Validated t) attempts) -> observe_pair attempts a b cert g idx digest role=None.
Proof. intros H. destruct (observe_pair _ _ _ _ _ _ _ _) as [ans|] eqn:E; [|reflexivity].
 apply checked_decision_witness in E as (t & I & _). contradiction (H t). Qed.
Definition locate attempts a b cert g idx digest role :=
 match observe_pair attempts a b cert g idx digest role with Some answer => answer | None => None end.
Theorem located_pair_single_snapshot attempts a b cert g idx digest role p :
 locate attempts a b cert g idx digest role = Some p ->
 exists t, In (Validated t) attempts /\ lookup t a b cert g idx digest role = Some p.
Proof. unfold locate. destruct (observe_pair _ _ _ _ _ _ _ _) as [answer|] eqn:E; [|discriminate].
 intros ->. eapply checked_decision_witness; eauto. Qed.
Theorem retired_located_pair_refuses attempts a b cert g idx digest p h es id :
 locate attempts a b cert g idx digest Source=Some p -> can_return h g=true ->
 begin_use (run es h) (serial_no (snd (fst p))) Read id=None.
Proof. intros L R. destruct (located_pair_single_snapshot _ _ _ _ _ _ _ _ _ L) as (t & _ & S).
 eapply retired_pair_endpoint_refuses; eauto. Qed.

(* The adapter looks up the pair for this miss, not the previous one. Even
   transport fallbacks cannot produce a plan if all their validated snapshots
   lack an open source. A cache hit needs no such plan (see BlockCacheRead). *)
Theorem no_open_source_no_miss_route attempts sink src cert g idx digest :
 (forall t, In (Validated t) attempts ->
    t src=None \/ exists y, t src=Some y /\ open_read y=false) ->
 locate attempts sink src cert g idx digest Sink=None.
Proof. intros H. destruct (locate _ _ _ _ _ _ _ _) as [p|] eqn:E; [|reflexivity].
 apply located_pair_single_snapshot in E as (t & I & L).
 destruct (H t I) as [N | (y & Y & C)].
 - unfold lookup in L. rewrite N in L. destruct (t sink); discriminate.
 - rewrite (closed_peer_not_discoverable t sink src cert g idx digest Sink y Y C) in L.
   discriminate. Qed.

(* Authenticate the request on one TLS connection, then query the current
   source and sink rows. A warm source follows this same admission path. *)
Definition admit_demand attempts src sink cert g idx digest tls_src tls_sink :=
 match locate attempts src sink cert g idx digest Source with
 | Some p => if (tls_src =? leaf (snd (fst p))) && (tls_sink =? leaf (snd (snd p)))
             then Some p else None
 | None => None end.
Theorem admitted_demand_has_current_pinned_rows attempts src sink cert g idx digest a b p :
 admit_demand attempts src sink cert g idx digest a b=Some p ->
 exists t x y, In (Validated t) attempts /\ t src=Some x /\ t sink=Some y /\
   open_read x=true /\ open_read y=true /\ a=leaf x /\ b=leaf y /\ p=((src,x),(sink,y)).
Proof. unfold admit_demand. destruct (locate _ _ _ _ _ _ _ _) as [q|] eqn:L; [|discriminate].
 destruct (_ && _) eqn:P; [|discriminate]. intros [= <-].
 apply located_pair_single_snapshot in L as (t & I & S).
 apply reciprocal_pair in S as (x & y & X & Y & -> & _ & _ & _ & _ & C & _).
 simpl in P. apply andb_true_iff in P as [A B]. apply Nat.eqb_eq in A,B.
 unfold compatible in C. rewrite !andb_true_iff in C. exists t,x,y. tauto. Qed.

(* The deployment pin can authenticate a demand without a live snapshot.
   Authentication does not authorize either endpoint to start a transfer. *)
Definition accept_sealed_demand sealed_sink tls_sink := sealed_sink =? tls_sink.
Definition admit_sealed_demand sealed_sink attempts src sink cert g idx digest tls_src tls_sink :=
 if accept_sealed_demand sealed_sink tls_sink then
   admit_demand attempts src sink cert g idx digest tls_src tls_sink
 else None.

Theorem authenticated_demand_without_validated_pair_cannot_send sealed_sink attempts src sink cert g idx digest a :
 accept_sealed_demand sealed_sink sealed_sink = true /\
 ((forall t, ~ In (Validated t) attempts) ->
  admit_sealed_demand sealed_sink attempts src sink cert g idx digest a sealed_sink = None).
Proof. unfold admit_sealed_demand, accept_sealed_demand, admit_demand, locate.
 rewrite Nat.eqb_refl. split; [reflexivity|]. intro H.
 rewrite no_validated_round_no_decision by exact H. reflexivity. Qed.

Theorem admitted_sealed_demand_needs_both_pins_and_snapshot sealed_sink attempts src sink cert g idx digest a b p :
 admit_sealed_demand sealed_sink attempts src sink cert g idx digest a b = Some p ->
 b = sealed_sink /\
 exists t x y, In (Validated t) attempts /\ t src=Some x /\ t sink=Some y /\
   open_read x=true /\ open_read y=true /\ a=leaf x /\ b=leaf y /\ p=((src,x),(sink,y)).
Proof. unfold admit_sealed_demand, accept_sealed_demand.
 destruct (sealed_sink =? b) eqn:E; [|discriminate].
 intro H. apply Nat.eqb_eq in E. split; [symmetry; exact E|].
 eapply admitted_demand_has_current_pinned_rows; eauto. Qed.

Print Assumptions authenticated_demand_without_validated_pair_cannot_send.
Print Assumptions admitted_sealed_demand_needs_both_pins_and_snapshot.
