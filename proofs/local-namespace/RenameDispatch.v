(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require Rename RenameRust RenameEffects RenameGeneration RenameKeep MoveReceipt Exchange.
Import ListNotations.
(* A route requests a receipt. It is not itself a successful reply. *)
Inductive call (I G:Type) := Refuse | Held | MoveAt (g:G) (victim:option I) | ExchangeAt (g:G).
Arguments Refuse {I G}. Arguments Held {I G}. Arguments MoveAt {I G}. Arguments ExchangeAt {I G}.
Definition route {I G} m (o:RenameEffects.outcome I) (next:option G) : call I G :=
 match RenameGeneration.finish o next with
 |RenameGeneration.Done RenameEffects.NoChange=>Held
 |RenameGeneration.Submit g v=>match RenameGeneration.target m with RenameGeneration.Names=>MoveAt g v|RenameGeneration.OppositeNames=>ExchangeAt g end
 |_=>Refuse end.
Definition required {I G} a (t:option I) (next:option G) : call I G :=
 match a with Rename.Keep=>Held|Rename.Move=>match next with Some g=>MoveAt g t|None=>Refuse end
 |Rename.Swap=>match next with Some g=>ExchangeAt g|None=>Refuse end|_=>Refuse end.
Lemma route_correct {I G} m (s:I) t a (next:option G) : Rename.allowed m s t a -> route m (RenameEffects.expected a t) next=required a t next.
Proof. intro A;destruct A;destruct m || idtac;destruct next;cbn;congruence. Qed.
Section Staging.
Context {Name I Map G:Type} (same:forall x y:Name,{x=y}+{x<>y}) (eqi:forall x y:I,{x=y}+{x<>y}).
Variables (lookup:Map->Name->option I) (erase:Map->Name->Map) (insert:Map->Name->I->Map*option I).
Hypothesis erase_law:forall d k q,lookup (erase d k) q=Rename.put same (lookup d) k None q.
Hypothesis insert_law:forall d k v q,lookup (fst (insert d k v)) q=Rename.put same (lookup d) k (Some v) q.
Hypothesis displaced_law:forall d k v,snd (insert d k v)=lookup d k.
Theorem compiled_route src dst d s m (next:option G) : lookup d src=Some s ->
 let t:=lookup d dst in let a:=RenameRust.eval eqi RenameRust.compiled m s t in
 let staged:=RenameEffects.run erase insert src dst (RenameEffects.lower a) d s t None in
 Rename.allowed m s t a /\ route m (snd staged) next=required a t next /\ forall q,lookup (fst staged) q=Rename.stage same a (lookup d) src dst q.
Proof. intro S;cbv zeta;pose proof (RenameEffects.compiled_rename_refines same eqi lookup erase insert erase_law insert_law displaced_law src dst d s m S) as (A&E&M);rewrite E;repeat split;auto;eapply route_correct;exact A. Qed.
End Staging.
Inductive evidence := Kept (bytes:list N) | Moved (bytes:list N) | Swapped (bytes:list N*list N).
Section Medium.
Variables (mode:Rename.mode) (src dst id:list N) (source:MoveReceipt.object) (victim:option MoveReceipt.object).
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (prior:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor prior roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation recover := (SelectedFile.recover hash disk ctx size valid [prior;tip]).
Local Abbreviation edge v q := (SelectedFile.edge hash disk ctx size v id q).
Local Abbreviation read q := (SelectedFile.read hash disk ctx size valid [prior;tip] (RootHeader.generation (RootCatalog.head tip)) id q).
Local Abbreviation held := (RenameKeep.review mode src dst id source hash disk ctx size eqp eqv eqk eqc links even p b x y prior roots stamp cursor).
Local Abbreviation move := (MoveReceipt.receipt mode src dst source victim hash disk ctx size id eqp eqv eqk eqc links even p b x y prior roots stamp cursor).
Definition swap v := Exchange.receipt src dst (MoveReceipt.ino source) (MoveReceipt.ino v) hash disk ctx size id eqp eqv
 (Exchange.at_side (MoveReceipt.place source) (MoveReceipt.place v)) (Exchange.at_side (MoveReceipt.file source) (MoveReceipt.file v)) eqk eqc links even p b x y prior roots stamp cursor.
Local Abbreviation target := (option_map MoveReceipt.ino victim).
Local Abbreviation a := (RenameRust.eval N.eq_dec RenameRust.compiled mode (MoveReceipt.ino source) target).
(* The publisher compares the recovered stamp with the requested successor.
   The caller and publisher must use the same writer head when computing it.
   In MoveAt the staged victim is for pruning, not a way to choose the old
   file to authenticate. compiled_route checks it against the pre-edit map. *)
Local Abbreviation generation := (RootHeader.generation (RootCatalog.head tip)).
Definition invoke (c:call N N) := match c with
 |Held=>option_map Kept held
 |MoveAt g _=>if (g=?generation)%N then option_map Moved move else None
 |ExchangeAt g=>if (g=?generation)%N then
     match victim with Some v=>option_map Swapped (swap v)|None=>None end else None
 |Refuse=>None end.
Definition reply next := invoke (route mode (RenameEffects.expected a target) next).
Lemma scheduled next : reply next=invoke (required a target next).
Proof. unfold reply;rewrite (route_correct mode (MoveReceipt.ino source));auto;apply (proj2 (RenameRust.compiled_exact N.eq_dec _ _ _ _));reflexivity. Qed.
Definition action ev := match ev with Kept _=>Rename.Keep|Moved _=>Rename.Move|Swapped _=>Rename.Swap end.
Theorem success_action next ev : reply next=Some ev -> Rename.allowed mode (MoveReceipt.ino source) target (action ev).
Proof.
 rewrite scheduled;pose proof (proj2 (RenameRust.compiled_exact N.eq_dec mode (MoveReceipt.ino source) target a) eq_refl) as A.
 destruct a;cbn [required];try discriminate.
 - cbn [invoke];destruct held;intros H;inversion H;exact A.
 - destruct next as [g|];cbn [invoke];try discriminate;destruct (g=?generation)%N;try discriminate;destruct move;intros H;inversion H;exact A.
 - destruct next as [g|];cbn [invoke];try discriminate;destruct (g=?generation)%N;try discriminate;destruct victim as [v|];try discriminate;destruct (swap v);intros H;inversion H;exact A.
Qed.
Theorem publication_generation next ev : reply next=Some ev ->
 match ev with Kept _=>True|_=>next=Some generation end.
Proof.
 rewrite scheduled;destruct a;cbn [required];try discriminate.
 - cbn [invoke];destruct held;intros H;inversion H;trivial.
 - destruct next as [g|];cbn [invoke];try discriminate;destruct (g=?generation)%N eqn:M;try discriminate.
   apply N.eqb_eq in M;destruct move;intros H;inversion H;congruence.
 - destruct next as [g|];cbn [invoke];try discriminate;destruct (g=?generation)%N eqn:M;try discriminate.
   apply N.eqb_eq in M;destruct victim as [v|];try discriminate;destruct (swap v);intros H;inversion H;congruence.
Qed.
Definition reads q bytes := forall off count,read q off count=Some(SparseRead.slice off count bytes).
Local Abbreviation graph_view := (@SelectedFile.view (@LiveGraph.state FilesystemTrace.placement Frame.key (list N*nat))).
Definition named (v:graph_view) q (i:N) := exists e,edge v q=Some e /\ CrashFileView.inode e=i.
Definition visible v ev := match ev with
 |Kept bs=>named v src (MoveReceipt.ino source) /\ edge v src=edge v dst /\ reads src bs /\ reads dst bs
 |Moved bs=>edge v src=None /\ named v dst (MoveReceipt.ino source) /\ reads dst bs
 |Swapped (l,r)=>exists displaced,victim=Some displaced /\ named v src (MoveReceipt.ino displaced) /\ named v dst (MoveReceipt.ino source) /\ reads src r /\ reads dst l end.
Theorem acknowledged next ev : VolumeCut.version prior<VolumeCut.version tip -> reply next=Some ev ->
 Rename.allowed mode (MoveReceipt.ino source) target (action ev) /\ TakeoverReceipt.mirror p b=Some prior /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v,recover=Some v /\ visible v ev.
Proof. intros G R;split;[eapply success_action;eauto|];rewrite scheduled in R;destruct a;cbn [required] in R;try discriminate.
 - cbn [invoke] in R;destruct held as [bs|] eqn:H;try discriminate;injection R as <-;apply (RenameKeep.acknowledged _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in H as (P&Q&F&v&e&Rec&_&S&D&N&_&W);repeat split;auto;exists v;split;auto;cbn [visible];repeat split;try congruence;unfold named,reads;eauto.
 - destruct next as [g|];cbn [invoke] in R;try discriminate;destruct (g=?generation)%N;try discriminate;destruct move as [bs|] eqn:H;try discriminate;injection R as <-;apply (MoveReceipt.acknowledged _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in H as (P&Q&F&v&e&Rec&S&D&N&_&W);repeat split;auto;exists v;split;auto;cbn [visible];repeat split;unfold named,reads;eauto.
 - destruct next as [g|];cbn [invoke] in R;try discriminate;destruct (g=?generation)%N;try discriminate;destruct victim as [obj|] eqn:V;try discriminate;destruct (swap obj) as [[l r]|] eqn:H;try discriminate;injection R as <-;unfold swap in H;apply (Exchange.acknowledged _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in H as (P&Q&F&v&Rec&Both);pose proof (Both Exchange.Left) as (e&D&N&W);pose proof (Both Exchange.Right) as (f&S&J&Z);cbn in D,N,W,S,J,Z;repeat split;auto;exists v;split;auto;cbn [visible];exists obj;repeat split;unfold named,reads;eauto. Qed.
(* Connect the private directory actually edited to the old operand identities.
   For publication [next] comes from checked increment of the writer's head;
   [prior;tip] is the pair observed at reply time. For Held it is the existing
   pair. No theorem here binds these abstract reads to an OS file descriptor. *)
Section Caller.
Context {Map:Type}.
Variables (lookup:Map->list N->option N) (erase:Map->list N->Map) (insert:Map->list N->N->Map*option N).
Local Abbreviation same := (list_eq_dec N.eq_dec).
Hypothesis erase_law:forall d k q,lookup (erase d k) q=Rename.put same (lookup d) k None q.
Hypothesis insert_law:forall d k v q,lookup (fst (insert d k v)) q=Rename.put same (lookup d) k (Some v) q.
Hypothesis displaced_law:forall d k v,snd (insert d k v)=lookup d k.
Theorem through_recovery d next ev : lookup d src=Some (MoveReceipt.ino source) -> lookup d dst=target ->
 VolumeCut.version prior<VolumeCut.version tip ->
 let staged:=RenameEffects.run erase insert src dst (RenameEffects.lower a) d (MoveReceipt.ino source) (lookup d dst) None in
 let selected:=route mode (snd staged) next in invoke selected=Some ev ->
 selected=required (action ev) (lookup d dst) next /\
 (forall q,lookup (fst staged) q=Rename.stage same (action ev) (lookup d) src dst q) /\
 TakeoverReceipt.mirror p b=Some prior /\ TakeoverReceipt.mirror x y=Some tip /\
 Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v,recover=Some v /\ visible v ev.
Proof.
 intros S D G;cbv zeta;intro H.
 pose proof (compiled_route same N.eq_dec lookup erase insert erase_law insert_law displaced_law src dst d (MoveReceipt.ino source) mode next S) as (_&C&M).
 rewrite D in C,M,H|-*;rewrite C in H;rewrite <-scheduled in H.
 apply (acknowledged _ _ G) in H as (A&P&Q&F&V).
 apply (RenameRust.compiled_exact N.eq_dec) in A;change (a=action ev) in A.
 rewrite <-A;repeat split;auto.
Qed.
End Caller.
End Medium.
