(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Require Import EditReuse.
Import ListNotations.

(* None is an old slot beyond the new EOF, not a hole in the output map.
   The visit list contains every old or new ordinal once. *)
Inductive job := Skip | CheckDrop | Prepare.
Definition classify (next:option staging) := match next with
  | Some Retain=>Skip | Some Build=>Prepare | Some Sparse|None=>CheckDrop end.
Definition changed (next:option staging) := match next with Some Retain=>false | _=>true end.
Definition builds (next:option staging) := match next with Some Build=>true | _=>false end.
Definition needs_check (allocated:bool) j := match j with Skip=>false | _=>allocated end.
Lemma check_coverage a next : needs_check a (classify next) = (a && changed next)%bool.
Proof. destruct next as [[]|],a; reflexivity. Qed.
Lemma union_ordinals old new i : In i (seq 0 (Nat.max old new)) <-> i<old \/ i<new.
Proof. rewrite in_seq; lia. Qed.

Section Pass.
Variables (allocated verified:nat->bool) (next:nat->option staging).
Definition required i := (allocated i && changed (next i))%bool.
Definition safe i := (negb (required i) || verified i)%bool.
Definition pending is_ := filter (fun i=>builds (next i)) is_.
Inductive event := Check (i:nat) | Fence (i:nat) | Persist (i:nat) | Publish.
Definition checked is_ := map Check (filter required is_).
(* The persistence continuation cannot run while any preflight work remains.
   Reverse the accumulator once so the payloads remain in ordinal order. *)
Fixpoint pass (is_ revbuf:list nat) (k:list nat->list event) : list event := match is_ with
  | []=>k (rev revbuf)
  | i::rest=>let j:=classify (next i) in
    let buf:=match j with Prepare=>i::revbuf | _=>revbuf end in
    if needs_check (allocated i) j then Check i ::
      (if verified i then pass rest buf k else [Fence i]) else pass rest buf k end.
Lemma buffer_step i buf : rev (match classify (next i) with Prepare=>i::buf | _=>buf end) =
  rev buf ++ pending [i].
Proof. unfold pending. cbn [filter]. destruct (next i) as [[]|]; cbn; rewrite ?app_nil_r; reflexivity. Qed.
Theorem pass_success is_ buf k : forallb safe is_=true ->
  pass is_ buf k = checked is_ ++ k (rev buf ++ pending is_).
Proof.
  revert buf; induction is_ as [|i rest IH]; intros buf H; cbn [pass] in *; [now rewrite app_nil_r|].
  apply andb_true_iff in H as [Good G]. unfold safe in Good; rewrite check_coverage; fold (required i).
  destruct (required i) eqn:R.
  - cbn in Good. rewrite Good,IH,buffer_step by exact G.
    unfold checked,pending in *; cbn [filter]; rewrite R. destruct (builds (next i)); cbn; rewrite <-app_assoc; reflexivity.
  - rewrite IH,buffer_step by exact G. unfold checked,pending; cbn [filter]; rewrite R.
    destruct (builds (next i)); cbn; rewrite <-app_assoc; reflexivity.
Qed.
Theorem pass_reject prefix bad rest buf k : forallb safe prefix=true -> safe bad=false ->
  pass (prefix++bad::rest) buf k = checked prefix ++ [Check bad; Fence bad].
Proof.
  revert buf; induction prefix as [|i pre IH]; intros buf Good Bad.
  - unfold safe in Bad. apply orb_false_iff in Bad as [R V]. apply negb_false_iff in R.
    cbn [app pass]; rewrite check_coverage; fold (required bad); now rewrite R,V.
  - apply andb_true_iff in Good as [G Rest]. cbn [app pass]; rewrite check_coverage; fold (required i).
    unfold checked; cbn [filter]; destruct (required i) eqn:R; cbn [map app].
    + unfold safe in G; rewrite R in G; cbn in G; rewrite G, IH by assumption; reflexivity.
    + apply IH; assumption.
Qed.
Lemma first_bad is_ : forallb safe is_=false -> exists pre bad rest, is_=pre++bad::rest /\ forallb safe pre=true /\ safe bad=false.
Proof. induction is_ as [|i is_ IH]; [discriminate|]. cbn [forallb]; destruct (safe i) eqn:S; cbn.
  - intro H; destruct (IH H) as [p [b [r [-> [G B]]]]]. exists (i::p),b,r; cbn; rewrite S; auto.
  - intros _; exists [],i,is_; auto. Qed.
Definition run is_ := pass is_ [] (fun ids=>map Persist ids ++ [Publish]).
Corollary verified_before_persist is_ : forallb safe is_=true ->
  run is_ = checked is_ ++ map Persist (pending is_) ++ [Publish].
Proof. apply pass_success. Qed.
Corollary failed_preflight_no_write is_ : forallb safe is_=false ->
  (forall n, ~ In (Persist n) (run is_)) /\ ~ In Publish (run is_).
Proof. intro H; destruct (first_bad _ H) as [p [b [r [-> [Good Bad]]]]].
  unfold run; rewrite pass_reject by assumption. split; [intro n|]; rewrite in_app_iff;
  unfold checked; intros [E|E]; try (apply in_map_iff in E as [x [K _]]; discriminate); cbn in E; intuition discriminate. Qed.
Corollary preflight_admits_exactly is_ : In Publish (run is_) <->
  forall i, In i is_ -> allocated i=true -> next i<>Some Retain -> verified i=true.
Proof.
  assert (E: forallb safe is_=true <-> forall i, In i is_ -> allocated i=true -> next i<>Some Retain -> verified i=true).
  { rewrite forallb_forall. split; intros H i I; specialize (H i I); unfold safe,required in *;
    destruct (allocated i), (next i) as [[]|], (verified i); cbn in *; intuition congruence. }
  rewrite <-E. destruct (forallb safe is_) eqn:G.
  - rewrite verified_before_persist by exact G. split; auto. intros _; apply in_or_app; right; apply in_or_app; right; cbn; auto.
  - pose proof (proj2 (failed_preflight_no_write _ G)); intuition discriminate.
Qed.
End Pass.
