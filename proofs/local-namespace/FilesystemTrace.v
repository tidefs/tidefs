(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require Frame Row NamespacePath CrashFileView FileKey FileMapCanonical FileMapWire EditRows RecoveredRead Leaf LiveGraph.
Import ListNotations.
Record placement := P {address:N; allocation:N; expected:Frame.reference}.
Definition at_ref r f := P (Row.offset r) (Row.allocation r) f.
Definition meta id role r := at_ref r (NamespacePath.request id role r).
Definition root e k r := at_ref r (Frame.Ref (Frame.K k (FileKey.file_object (CrashFileView.inode e)) (Row.revision r) 0 (CrashFileView.dataset e))
 (N.to_nat (Row.payload_len r)) (Row.digest r)).
Definition data e r := at_ref r (RecoveredRead.file_ref (CrashFileView.dataset e) (CrashFileView.inode e) r).
Section Walk.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (m:Frame.member) (size:N).
Definition fetch p := Frame.read_frame hash disk m size m (allocation p) (address p) (expected p).
(* A fetch always owns an allocator visit. Splitting payload decoding from the
   visits in the specification must not require buffering a trace in Rust. *)
Inductive job (A:Type) := Done (a:A) | Stop | Fetch (p:placement) (next:list N -> job A).
Arguments Done {A}. Arguments Stop {A}. Arguments Fetch {A}.
Fixpoint bind {A B} (x:job A) (f:A->job B) := match x with Done a=>f a | Stop=>Stop | Fetch p k=>Fetch p (fun b=>bind (k b) f) end.
Fixpoint dry {A} (x:job A) : option (A*list placement) := match x with Done a=>Some (a,[]) | Stop=>None | Fetch p k=>
 match fetch p with None=>None | Some b=>match dry (k b) with None=>None | Some (a,ps)=>Some (a,p::ps) end end end.
Fixpoint run {S A} (admit:S->placement->option S) (s:S) (x:job A) : option (A*S) := match x with Done a=>Some (a,s) | Stop=>None | Fetch p k=>
 match admit s p with None=>None | Some s'=>match fetch p with None=>None | Some b=>run admit s' (k b) end end end.
Fixpoint fold_visits {S} (admit:S->placement->option S) (s:S) ps := match ps with []=>Some s | p::rest=>match admit s p with
 Some s'=>fold_visits admit s' rest | None=>None end end.
Theorem interleaving_exact {S A} admit (x:job A) (s:S) : run admit s x = match dry x with None=>None | Some (a,ps)=>
 option_map (fun s'=>(a,s')) (fold_visits admit s ps) end.
Proof. revert s;induction x as [a| |p k IH];intro s;cbn [dry run fold_visits];auto.
 destruct (fetch p) as [b|]; [|now destruct (admit s p)]. destruct (admit s p) as [s'|] eqn:G;
 [rewrite IH|]; destruct (dry (k b)) as [[v ps]|]; cbn [fold_visits];now rewrite ?G. Qed.
Lemma dry_bind {A B} (x:job A) (f:A->job B) : dry (bind x f)=match dry x with None=>None | Some (a,ps)=>
 option_map (fun z=>(fst z,ps++snd z)) (dry (f a)) end.
Proof. induction x as [a| |p k IH]; cbn [bind dry]; [destruct (dry (f a)) as [[? ?]|];reflexivity|reflexivity|].
 destruct (fetch p) as [b|]; [|reflexivity]. rewrite IH; destruct (dry (k b)) as [[v ps]|]; [destruct (dry (f v)) as [[? ?]|]|];reflexivity. Qed.
Fixpoint children e (cs:list FileMapWire.desc) : job unit := match cs with []=>Done tt | EditRows.Hole _::xs=>children e xs
 | EditRows.Data r::xs=>Fetch (data e r) (fun _=>children e xs) end.
Definition data_edges e := flat_map (fun c:FileMapWire.desc=>match c with EditRows.Data r=>[data e r] | _=>[] end).
Lemma children_exact e cs : dry (children e cs)=if forallb (CrashFileView.readable hash m size disk e) cs then Some (tt,data_edges e cs) else None.
Proof. induction cs as [|[r|w] xs IH];cbn [children dry forallb CrashFileView.readable];auto.
 - change (fetch (data e r)) with (CrashFileView.child hash m size disk e r). rewrite IH.
   destruct (CrashFileView.child _ _ _ _ _ _), (forallb (CrashFileView.readable hash m size disk e) xs);reflexivity.
Qed.
Definition file e : job CrashFileView.view := match CrashFileView.root_ref e with None=>Stop | Some (k,r)=>Fetch (root e k r) (fun b=>
 match k with Frame.Data=>Done (CrashFileView.Direct r) | Frame.Metadata=>match FileMapCanonical.stream_map (N.to_nat (CrashFileView.inode e)) (Row.revision r) b with
 None=>Stop | Some cs=>bind (children e cs) (fun _=>Done (CrashFileView.Indirect cs)) end end) end.
Definition extra e v := match v with CrashFileView.Direct _=>[] | CrashFileView.Indirect cs=>data_edges e cs end.
Lemma file_exact e : dry (file e)=match CrashFileView.root_ref e,CrashFileView.open_view hash m size disk e with
 Some (k,r),Some v=>Some (v,root e k r::extra e v) | _,_=>None end.
Proof. unfold file,CrashFileView.open_view,CrashFileView.descriptor; destruct (CrashFileView.root_ref e) as [[k r]|];cbn [dry];[|reflexivity].
 change (fetch (root e k r)) with (CrashFileView.root_fetch hash m size disk e k r). destruct (CrashFileView.root_fetch _ _ _ _ _ _ _) as [b|];[|reflexivity].
 destruct k;[reflexivity|]. destruct (FileMapCanonical.stream_map _ _ _) as [cs|];[|reflexivity]. rewrite dry_bind,children_exact.
 cbn [option_map dry fst snd extra];destruct (forallb (CrashFileView.readable hash m size disk e) cs);cbn [option_map fst snd extra];now rewrite ?app_nil_r. Qed.
Definition file_edge e p := exists k r v, CrashFileView.root_ref e=Some (k,r) /\ CrashFileView.open_view hash m size disk e=Some v /\
 (p=root e k r \/ exists cs child,v=CrashFileView.Indirect cs /\ In (EditRows.Data child) cs /\ p=data e child).
Lemma extra_in e v p : In p (extra e v) <-> exists cs r,v=CrashFileView.Indirect cs /\ In (EditRows.Data r) cs /\ p=data e r.
Proof. destruct v as [r|cs];cbn [extra];[split;[contradiction|intros (?&?&E&_);discriminate]|]. unfold data_edges; rewrite in_flat_map; split.
 - intros ([r|w]&I&At);cbn in At;try contradiction. exists cs,r;intuition congruence.
 - intros (xs&r&[= <-]&I&->);exists (EditRows.Data r);cbn;auto. Qed.
Fixpoint files id rev is_ : job unit := match is_ with []=>Done tt | i::xs=>bind (file (NamespacePath.edge id rev i)) (fun _=>files id rev xs) end.
Theorem files_coverage id rev is_ ps : dry (files id rev is_)=Some (tt,ps) -> forall p,
 In p ps <-> exists i, In i is_ /\ file_edge (NamespacePath.edge id rev i) p.
Proof. revert ps;induction is_ as [|i xs IH];intros ps H p;cbn [files dry] in H.
 - injection H as <-;split;[contradiction|intros (j&J&_);contradiction].
 - rewrite dry_bind,file_exact in H. set (e:=NamespacePath.edge id rev i) in *.
   destruct (CrashFileView.root_ref e) as [[k r]|] eqn:R;try discriminate;destruct (CrashFileView.open_view _ _ _ _ e) as [v|] eqn:V;try discriminate.
   destruct (dry (files _ _ xs)) as [[[] rest]|] eqn:F;try discriminate. injection H as <-. cbn [fst snd].
   cbn [In];rewrite in_app_iff,extra_in,(IH rest eq_refl p).
   split.
   + intros [Eq|[Kids|(j&J&A)]].
     * exists i;split;[now left|]. exists k,r,v;repeat split;auto.
     * exists i;split;[now left|]. exists k,r,v;repeat split;auto.
     * exists j;split;[now right|exact A].
   +
   intros (j&[<-|J]&A);[|right;right;eauto]. change (file_edge e p) in A. destruct A as (k'&r'&v'&R'&V'&A).
   rewrite R in R';rewrite V in V';injection R' as <- <-;injection V' as <-;intuition congruence. Qed.
(* Directory admission and linked-inode reconciliation may refuse a graph.
   Successful visits are driven by inode rows, never by the count of names. *)
Variable admit_rows : N -> list (list N) -> list (list N) -> bool.
Definition tree id manifest : job unit := Fetch (meta id NamespacePath.Manifest manifest) (fun b=>match NamespacePath.split_manifest (Row.revision manifest) b with
 | Some (dir,tab)=>Fetch (meta id NamespacePath.Directory dir) (fun db=>match Leaf.decode Leaf.format1_payload (NamespacePath.tag NamespacePath.Directory) (NamespacePath.stride NamespacePath.Directory) db with
 | Some ds=>Fetch (meta id NamespacePath.Inodes tab) (fun ib=>match Leaf.decode Leaf.format1_payload (NamespacePath.tag NamespacePath.Inodes) (NamespacePath.stride NamespacePath.Inodes) ib with
 | Some is_=>if admit_rows (Row.revision dir) ds is_ then files id (Row.revision tab) is_ else Stop | None=>Stop end) | None=>Stop end) | None=>Stop end).
Theorem filesystem_coverage id manifest ps : dry (tree id manifest)=Some (tt,ps) -> exists dir tab ds is_,
 NamespacePath.tables hash disk m size id manifest=Some (dir,tab) /\ NamespacePath.leaf_rows hash disk m size id NamespacePath.Directory dir=Some ds /\
 NamespacePath.leaf_rows hash disk m size id NamespacePath.Inodes tab=Some is_ /\ admit_rows (Row.revision dir) ds is_=true /\
 forall p, In p ps <-> In p [meta id NamespacePath.Manifest manifest;meta id NamespacePath.Directory dir;meta id NamespacePath.Inodes tab] \/
 exists i,In i is_ /\ file_edge (NamespacePath.edge id (Row.revision tab) i) p.
Proof. unfold tree;cbn [dry]. destruct (fetch (meta id NamespacePath.Manifest manifest)) as [b|] eqn:M;try discriminate.
 destruct (NamespacePath.split_manifest _ b) as [[d i]|] eqn:T;cbn [dry];try discriminate.
 destruct (fetch (meta id NamespacePath.Directory d)) as [db|] eqn:D;try discriminate.
 destruct (Leaf.decode Leaf.format1_payload (NamespacePath.tag NamespacePath.Directory) (NamespacePath.stride NamespacePath.Directory) db) as [ds|] eqn:Ds;cbn [dry];try discriminate.
 destruct (fetch (meta id NamespacePath.Inodes i)) as [ib|] eqn:I;try discriminate.
 destruct (Leaf.decode Leaf.format1_payload (NamespacePath.tag NamespacePath.Inodes) (NamespacePath.stride NamespacePath.Inodes) ib) as [is_|] eqn:Is;try discriminate.
 destruct (admit_rows (Row.revision d) ds is_) eqn:A;try discriminate. destruct (dry (files id (Row.revision i) is_)) as [[[] rest]|] eqn:F;try discriminate.
 intros [= <-];exists d,i,ds,is_. change (NamespacePath.fetch hash disk m size id NamespacePath.Manifest manifest=Some b) in M.
 change (NamespacePath.fetch hash disk m size id NamespacePath.Directory d=Some db) in D.
 change (NamespacePath.fetch hash disk m size id NamespacePath.Inodes i=Some ib) in I.
 unfold NamespacePath.tables,NamespacePath.leaf_rows;rewrite M,D,I,T,Ds,Is,A;repeat split;try reflexivity;
 pose proof (files_coverage _ _ _ _ F p);cbn [In] in *;tauto. Qed.
End Walk.

Section Allocator.
Definition identity p := Frame.identity (expected p).
Definition content p := (Frame.digest (expected p),Frame.declared (expected p)).
Local Abbreviation M := (@LiveGraph.maps placement Frame.key (list N*nat)).
Variables (eqp:forall x y:placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y})
 (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (prev limit:N) (previous:list N).
Definition visit (s:list N*M) p := if LiveGraph.safe address identity content eqp eqc prev limit previous (fst s) (snd s) p then
 Some (address p::fst s,LiveGraph.add address identity content eqk (snd s) p) else None.
Lemma visits_refine xs seen registry : option_map snd (fold_visits visit (seen,registry) xs)=
 LiveGraph.scan address identity content eqp eqk eqc prev limit previous xs seen registry.
Proof. revert seen registry;induction xs as [|p xs IH];intros;cbn [fold_visits LiveGraph.scan visit fst snd];auto.
 unfold visit;cbn [fst snd];destruct (LiveGraph.safe _ _ _ _ _ _ _ _ _ _ _);[apply IH|reflexivity]. Qed.
Theorem named_placement_allocated hash disk m size admit_rows id manifest name e p seen registry result :
 run hash disk m size visit (seen,registry) (tree admit_rows id manifest)=Some (tt,result) ->
 NamespacePath.resolve hash disk m size id manifest name=Some e -> file_edge hash disk m size e p ->
 LiveGraph.recorded address identity content (snd result) p /\ (address p<limit)%N /\ ((prev<=address p)%N \/ In (address p) previous).
Proof. rewrite interleaving_exact. destruct (dry _ _ _ _ _) as [[[] ps]|] eqn:Walk;try discriminate.
 destruct (fold_visits _ _ _) as [after|] eqn:F;try discriminate. intros [= <-] Named Edge.
 pose proof (visits_refine ps seen registry) as A;rewrite F in A.
 destruct (LiveGraph.scan_sound _ _ _ _ _ _ _ _ _ _ _ _ _ (eq_sym A)) as [_ [All _]]. apply All.
 destruct (filesystem_coverage _ _ _ _ _ _ _ _ Walk) as (dir&tab&ds&is_&T&D&I&_&Reach).
 unfold NamespacePath.resolve in Named;rewrite T,D,I in Named. apply NamespacePath.lookup_origin in Named as (d&i&_&J&_&_&->).
 apply Reach;right;eauto. Qed.
End Allocator.

Inductive effect := Admit | Verify.
Definition frame_effects := [Admit; Verify].
Definition eval_frame {S} (admit:S->placement->option S) (read:placement->option (list N)) s p effects :=
 match effects with [Admit; Verify]=>match admit s p with Some next=>option_map (fun bytes=>(bytes,next)) (read p) | None=>None end | _=>None end.
Lemma enter_fetch hash disk m size {S A} admit (s:S) p (next:list N->job A) :
 run hash disk m size admit s (@Fetch A p next)=match eval_frame admit (fetch hash disk m size) s p frame_effects with
 | Some (b,s')=>run hash disk m size admit s' (next b) | None=>None end.
Proof. cbn [eval_frame frame_effects run]. destruct (admit s p);[destruct (fetch _ _ _ _ p)|];reflexivity. Qed.
