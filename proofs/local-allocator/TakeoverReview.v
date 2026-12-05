(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require TakeoverBudget Frontier Frame Row RootCatalog RootHeader RootReferences ImportExtent ImportScan.
Import ListNotations.
Local Abbreviation row := RootReferences.allocator.
Definition after p := TakeoverBudget.offset p + (if TakeoverBudget.rewrite_allocator p then 4096 else 0).
Definition rewrite_with {B} (both:B->B->B) same_slot same_key := both same_slot same_key.
Definition origin p (same:bool) rs := if TakeoverBudget.rewrite_allocator p then rewrite_with andb
 (RootReferences.addr (row rs)=?N.of_nat (TakeoverBudget.offset p))%N
 (RootReferences.revision (row rs)=?N.of_nat (TakeoverBudget.generation p))%N else same.
(* The clean branch uses the previously selected allocator without accepting
   a new placement from the append callback. Test the live cursor separately
   from the free frontier recovered from the candidate reference. *)
Definition review p same cursor hash raw ctx size rs := if origin p same rs && (cursor=?after p) then
 match Frontier.read_root hash raw ctx size rs with Some s=>(s=?N.of_nat (after p))%N |None=>false end else false.
Theorem reviewed_exact p same cursor hash raw c size rs : review p same cursor hash raw c size rs=true <->
 cursor=after p /\ Frontier.read_root hash raw c size rs=Some (N.of_nat (after p)) /\
 (if TakeoverBudget.rewrite_allocator p then RootReferences.addr (row rs)=N.of_nat (TakeoverBudget.offset p) /\ RootReferences.revision (row rs)=N.of_nat (TakeoverBudget.generation p) else same=true).
Proof. unfold review,origin,rewrite_with;destruct (TakeoverBudget.rewrite_allocator p);destruct (cursor=?after p) eqn:E;apply Nat.eqb_eq in E || apply Nat.eqb_neq in E;
 repeat match goal with |-context [(?x=? ?y)%N]=>destruct (N.eqb_spec x y) end;try destruct same;cbn [andb];destruct (Frontier.read_root _ _ _ _ _) as [s|];try rewrite N.eqb_eq;intuition congruence. Qed.
Theorem canonical_frontier p same cursor hash raw c size rs : RootHeader.sized c -> RootReferences.typed3 rs -> Frame.layout size -> Frontier.fits size ->
 (forall a b,raw a=Some b -> Row.octets b) -> review p same cursor hash raw c size rs=true ->
 exists im,raw (RootReferences.addr (row rs))=Some im /\ im=Frame.image (RootCatalog.key c RootCatalog.Alloc (RootReferences.revision (row rs))) (Frontier.encode (Frontier.hi size) (N.of_nat (after p))) /\ hash im=RootCatalog.nums (RootReferences.digest (row rs)).
Proof. intros C T L F Bytes V;apply reviewed_exact in V as (_&D&_);unfold Frontier.read_root in D;destruct (Frame.read_frame _ _ _ _ _ _ _ _) as [bs|] eqn:R;try discriminate.
 apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L (RootCatalog.binding_typed _ _ _ C T)) in R as (_&_&_&_&_&im&At&_&_&Img&Digest).
 pose proof (Bytes _ _ At) as Oct;rewrite Img in Oct;unfold Frame.image in Oct;apply Forall_app in Oct as [_ Oct];apply Forall_app in Oct as [B _]. apply (Frontier.frontier_exact _ _ _ B F) in D as [_ ->];exists im;auto. Qed.
Theorem space_survives_review limit tip frames start end_ scan p same cursor hash raw c size rs :
 TakeoverBudget.plan limit 4096 tip frames start end_ scan=TakeoverBudget.Ready p -> review p same cursor hash raw c size rs=true ->
 cursor+frames*4096<=end_ /\ Frontier.read_root hash raw c size rs=Some (N.of_nat cursor).
Proof. intros Plan OK;apply (TakeoverBudget.plan_exact limit 4096 tip frames start end_ _ p ltac:(lia)) in Plan as (n&S&B&G&Fit&->);apply reviewed_exact in OK as [-> [R _]];split;auto. Qed.
Theorem skipped_safe disk data hole read cap start end_ limit tip frames p same cursor hash raw c size rs addr : ImportExtent.honest disk data -> ImportScan.faithful_read disk read ->
 TakeoverBudget.plan limit 4096 tip frames start end_ (fun _=>ImportScan.import_scan cap (ImportExtent.seek data hole) read start end_ 4095)=TakeoverBudget.Ready p ->
 review p same cursor hash raw c size rs=true -> start<=addr<end_ -> disk addr=true -> addr<TakeoverBudget.offset p /\ addr<cursor.
Proof. intros H R P V B SetBit;apply (TakeoverBudget.plan_exact limit 4096 tip frames start end_ _ p ltac:(lia)) in P as (n&Sc&_&_&_&->). apply reviewed_exact in V as [-> _];pose proof (ImportExtent.torn_byte_preserved _ _ _ _ _ _ _ _ _ _ H R Sc B SetBit) as Earlier;unfold after;cbn [TakeoverBudget.offset];lia. Qed.
