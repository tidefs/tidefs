(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat Lia.
Require EditReuse EditBytes EditLayout FileEditBytes FileEditAdmission CrashFileView LiveFileMap SparseSeek TakeoverReceipt VolumeCut.
Import ListNotations.
(* A source placement's length matters: a zero-width direct root is not an
   allocated prefix when extending an empty file. Never infer a hole from bytes. *)
Definition data_with {B} (choose:B->B->B->B) (both either:B->B->B) (neg:B->B) hit punch present covered empty occupied :=
 choose hit (either (neg punch) (both present (neg covered))) (either empty occupied).
Definition has (p:option nat) := match p with None=>false|Some _=>true end.
Definition occupied (p:option nat) := match p with Some (S _)=>true|_=>false end.
Definition data p size hit op covered := data_with (fun b x y=>if b:bool then x else y) andb orb negb hit (EditReuse.punched op) (has p) covered (size=?0) (occupied p).
Theorem planner_agrees p size hit op covered : data p size hit op covered=match EditReuse.choice p size hit op covered with EditReuse.Sparse=>false|_=>true end.
Proof. unfold data,data_with,EditReuse.choice,EditReuse.route,EditReuse.route_with;destruct p as [[|k]|],size as [|w],hit,op,covered;cbn [has occupied EditReuse.punched Nat.eqb Nat.ltb Nat.leb orb andb negb];try reflexivity;destruct (k=?w);reflexivity. Qed.
Definition shape := (bool * SparseSeek.runs)%type.
Definition indirect v := match v with CrashFileView.Indirect _=>true|_=>false end.
Definition layout v : shape := (indirect v,map LiveFileMap.run (CrashFileView.chunks v)).
Definition prior (s:shape) i := match nth_error (snd s) i with Some(true,w)=>Some w|_=>None end.
Definition opkind op := match op with FileEditBytes.Write _=>EditBytes.Write|FileEditBytes.Punch _=>EditBytes.Punch end.
Definition slot s page len at_ op i := let w:=EditLayout.width_at page len i in let '(lo,hi):=EditBytes.overlap (i*page) w at_ (FileEditBytes.span op) in
 (data (prior s i) w (lo<?hi) (opkind op) (hi-lo=?w),w).
Definition expected s page len at_ op : shape := let cells:=map (slot s page len at_ op) (seq 0 (EditLayout.chunks_for len page)) in
 (EditLayout.is_map page len (negb (fst (hd (true,0) cells))),cells).
Lemma slot_at s page len at_ op i : i<EditLayout.chunks_for len page -> nth_error (snd (expected s page len at_ op)) i=Some(slot s page len at_ op i).
Proof. intro I;unfold expected;cbn [snd];rewrite nth_error_map. assert (H:nth_error (seq 0 (EditLayout.chunks_for len page)) i=Some i). { rewrite nth_error_nth' with (d:=0) by (rewrite length_seq;exact I). rewrite seq_nth by exact I;reflexivity. } now rewrite H. Qed.
Definition frames_with {T} (one:T) (plus:T->T->T) (is_map:bool) (children:T) := if is_map then plus one children else one.
Definition frames (s:shape) := frames_with 1 Nat.add (fst s) (length (filter (@fst bool nat) (snd s))).
Definition cell_equal (x y:bool*nat) : {x=y}+{x<>y}.
Proof. decide equality;[apply Nat.eq_dec|apply Bool.bool_dec]. Defined.
Definition shape_equal (a b:shape) : {a=b}+{a<>b}.
Proof. decide equality;[apply list_eq_dec,cell_equal|apply Bool.bool_dec]. Defined.
Definition same (a b:shape) := if shape_equal a b then true else false.
Lemma same_exact a b : same a b=true <-> a=b.
Proof. unfold same;destruct (shape_equal a b);intuition congruence. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N) (n:N).
Local Abbreviation select := (fun r=>FileEditAdmission.select hash disk size ctx r id n).
Local Abbreviation recover := (CrashFileView.open_view hash (RootCatalog.who ctx) size disk).
Definition inode r := match select r with Some e=>recover e|None=>None end.
Definition check old tip len at_ op := match inode old,inode tip with Some s,Some t=>same (layout t) (expected (layout s) FileMapWire.max len at_ op)|_,_=>false end.
Theorem recovered_allocation old tip len at_ op : check old tip len at_ op=true <-> exists s t,inode old=Some s /\ inode tip=Some t /\ layout t=expected (layout s) FileMapWire.max len at_ op.
Proof. unfold check;destruct (inode old) as [s|],(inode tip) as [t|];try (split;[discriminate|intros (?&?&A&B&_);congruence]);rewrite same_exact;split;[intro E;exists s,t;auto|intros (?&?&[= <-]&[= <-]&E);exact E]. Qed.
Theorem seeks_and_charge old tip len at_ op : check old tip len at_ op=true -> exists s t,let want:=expected (layout s) FileMapWire.max len at_ op in inode old=Some s /\ inode tip=Some t /\ frames (layout t)=frames want /\ forall kind off, SparseSeek.answer (SparseSeek.eligible kind off (snd want)) (SparseSeek.seek kind off (snd (layout t))).
Proof. rewrite recovered_allocation;intros (s&t&S&T&E);exists s,t;cbv zeta;rewrite <-E;repeat split;auto using SparseSeek.seek_is_first. Qed.
Variables (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (place:FilesystemTrace.placement) (fresh:CrashFileView.view).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation bytes := (FileEditBytes.receipt hash disk ctx size id n eqp eqk eqc eqv links even p b x y old roots stamp cursor place fresh).
Definition receipt len at_ op := bytes len at_ op && check old tip len at_ op.
Theorem acknowledged len at_ op : VolumeCut.version old<VolumeCut.version tip -> receipt len at_ op=true -> exists src dst before prior after,
 select old=Some src /\ select tip=Some dst /\ recover src=Some prior /\ recover dst=Some after /\ FileEditBytes.whole hash disk ctx size src=Some before /\ layout after=expected (layout prior) FileMapWire.max len at_ op /\ forall off count,CrashFileView.observe hash (RootCatalog.who ctx) size disk dst off count=Some(SparseRead.slice off count (FileEditBytes.want before len at_ op)).
Proof. intros G R;apply andb_true_iff in R as [B A];apply (FileEditBytes.acknowledged _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in B as (_&_&before&src&dst&W&S&T&Read);apply recovered_allocation in A as (prior&after&P&Q&E);unfold inode in P,Q;rewrite S in P;rewrite T in Q;exists src,dst,before,prior,after;auto 12. Qed.
Theorem wrong_map_refuses len at_ op s t : inode old=Some s -> inode tip=Some t -> layout t<>expected (layout s) FileMapWire.max len at_ op -> receipt len at_ op=false.
Proof. intros S T Bad;destruct (receipt _ _ _) eqn:R;auto;apply andb_true_iff in R as [_ C];apply recovered_allocation in C as (s'&t'&A&B&E);congruence. Qed.
End Medium.
