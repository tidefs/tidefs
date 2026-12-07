(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Lia.
Require RootImage GenesisReceipt GenesisScan SelectedFile PoolTrace Frontier SelectedRepair TakeoverReceipt.
Import ListNotations.
Section Medium.
Variables (seal:RootHeader.octets->RootHeader.octets) (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list(list N)->list(list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool).
Definition formatted_end := (Frame.label+N.of_nat (length RootCatalog.roles)*Frame.block)%N.
Definition gen r := N.to_nat (RootHeader.generation (RootCatalog.head r)).
Local Abbreviation recover d := (SelectedFile.recover hash d ctx size (PoolTrace.validate hash d ctx size rows eqp eqk eqc)).
Definition graph d r := match recover d [r] with Some v=>
 match Frontier.read_root hash d ctx size (RootCatalog.roots (SelectedFile.source v)) with Some fr=>Some(SelectedFile.entries v,N.to_nat fr)|None=>None end|None=>None end.
(* For genesis the first record is on odd parity. The generic receipt's
   successor builder is unused; its graph is visited only after the scan
   and owner check agree on the singleton. No mounted barrier is involved. *)
Definition observe d held want cursor := match RootImage.read seal ctx size d true with None=>None|Some q=>
 match GenesisScan.scan links (gen held) (RootImage.p q) (RootImage.b q) (RootImage.x q) (RootImage.y q) with GenesisScan.Refused _=>None|GenesisScan.Retained rs=>
 GenesisReceipt.receipt SelectedRepair.eqr (fun _=>TakeoverReceipt.mirror (RootImage.x q) (RootImage.y q)) gen (fun r=>r) (graph d) want (N.to_nat cursor) (N.to_nat formatted_end) held rs end end.
Lemma odd_pair d q : RootImage.read seal ctx size d true=Some q -> RootImage.pair seal ctx size d 1=Some(RootImage.x q,RootImage.y q).
Proof. unfold RootImage.read;destruct (RootImage.pair seal ctx size d 0) as [[p b]|], (RootImage.pair seal ctx size d 1) as [[x y]|];try discriminate;intros [= <-];reflexivity. Qed.
Theorem exact d held want cursor r : observe d held want cursor=Some r <->
 r=want /\ gen want=1 /\ held=want /\ cursor=formatted_end /\ exists q v,
 RootImage.read seal ctx size d true=Some q /\ GenesisScan.scan links (gen held) (RootImage.p q) (RootImage.b q) (RootImage.x q) (RootImage.y q)=GenesisScan.Retained [want] /\
 TakeoverReceipt.mirror (RootImage.x q) (RootImage.y q)=Some want /\ recover d [want]=Some v /\ SelectedFile.source v=want /\ SelectedFile.entries v=[] /\ Frontier.read_root hash d ctx size (RootCatalog.roots want)=Some formatted_end.
Proof. unfold observe;split.
 - destruct (RootImage.read _ _ _ _ _) as [q|] eqn:Q;try discriminate;destruct (GenesisScan.scan _ _ _ _ _ _) as [err|rs] eqn:S;try discriminate.
   intro O;apply (GenesisReceipt.receipt_exact _ SelectedRepair.equality) in O as (->&G&H&->&M&A&C);apply N2Nat.inj in C;subst cursor.
   unfold graph in A;destruct (recover d [want]) as [v|] eqn:V;try discriminate.
   destruct (SelectedFile.last_view hash d ctx size _ [] want v V) as [Src Cat];rewrite Src in A.
   destruct (Frontier.read_root _ _ _ _ _) as [fr|] eqn:F;try discriminate;injection A as E B;change (N.to_nat fr=N.to_nat formatted_end) in B;apply N2Nat.inj in B;subst fr.
   split;[reflexivity|split;[exact G|split;[exact H|split;[reflexivity|exists q,v;auto 10]]]].
 - intros (->&G&H&->&q&v&Q&S&M&V&Src&E&F);rewrite Q,S;apply (GenesisReceipt.receipt_exact _ SelectedRepair.equality).
   assert (graph d want=Some([],N.to_nat formatted_end)) as A by (unfold graph;now rewrite V,Src,F,E).
   auto 9. Qed.
Theorem physical_receipt d held want cursor r : RootHeader.sized ctx -> observe d held want cursor=Some r ->
 RootImage.both_at d size 1 (SelectedRepair.image seal ctx r) /\ RootCatalog.load hash d size ctx (RootCatalog.roots r)=Some [] /\ Frontier.read_root hash d ctx size (RootCatalog.roots r)=Some formatted_end.
Proof. intros C O;apply exact in O as (->&_&_&_&q&v&Q&_&M&V&_&E&F).
 destruct (SelectedFile.last_view hash d ctx size _ [] want v V) as [_ L];rewrite E in L;split;[|auto].
 exact (RootImage.same_bytes seal ctx size d 1 _ _ want C (odd_pair _ _ Q) M). Qed.
Theorem lost_copy d held want cursor q : RootImage.read seal ctx size d true=Some q ->
 (RootImage.x q=RootCatalog.Blank \/ RootImage.y q=RootCatalog.Blank) -> observe d held want cursor=None.
Proof. intros Q Lost;destruct (observe d held want cursor) as [r|] eqn:O;auto.
 apply exact in O as (_&_&_&_&z&v&Q'&_&M&_);rewrite Q in Q';injection Q' as <-.
 apply TakeoverReceipt.mirror_exact in M;intuition congruence. Qed.
End Medium.
