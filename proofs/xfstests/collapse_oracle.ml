
(** val length : 'a1 list -> int **)

let rec length = function
| [] -> 0
| _ :: l' -> Stdlib.Int.succ (length l')

(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val add : int -> int -> int **)

let rec add = (+)

(** val mul : int -> int -> int **)

let rec mul = ( * )

module Nat =
 struct
  (** val ltb : int -> int -> bool **)

  let ltb n m =
    (<=) (Stdlib.Int.succ n) m
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val seq : int -> int -> int list **)

let rec seq start len =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun len0 -> start :: (seq (Stdlib.Int.succ start) len0))
    len

(** val repeat : 'a1 -> int -> 'a1 list **)

let rec repeat x n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun k -> x :: (repeat x k))
    n

(** val nth : int -> 'a1 list -> 'a1 -> 'a1 **)

let rec nth n l default =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> match l with
              | [] -> default
              | x :: _ -> x)
    (fun m -> match l with
              | [] -> default
              | _ :: l' -> nth m l' default)
    n

(** val firstn : int -> 'a1 list -> 'a1 list **)

let rec firstn n l =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun n0 -> match l with
               | [] -> []
               | a :: l0 -> a :: (firstn n0 l0))
    n

(** val skipn : int -> 'a1 list -> 'a1 list **)

let rec skipn n l =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> l)
    (fun n0 -> match l with
               | [] -> []
               | _ :: l0 -> skipn n0 l0)
    n

(** val fold_left : ('a1 -> 'a2 -> 'a1) -> 'a2 list -> 'a1 -> 'a1 **)

let rec fold_left f l a0 =
  match l with
  | [] -> a0
  | b :: l0 -> fold_left f l0 (f a0 b)

(** val cut : int -> int -> 'a1 list -> 'a1 list **)

let cut off len xs =
  app (firstn off xs) (skipn (add off len) xs)

type op =
| Write of int * int
| Reserve of int * int
| Punch of int * int
| Sync

type stage = { setup : op list; offset : int; amount : int }

(** val tag : int -> int -> int **)

let tag generation i =
  add
    (add (Stdlib.Int.succ 0)
      (mul (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
        (Stdlib.Int.succ 0))))) generation))
    i

(** val extend5 : int list -> int list **)

let extend5 xs =
  firstn (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))))
    (app xs
      (repeat 0 (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
        (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))

(** val paint : (int -> int) -> int -> int -> int list -> int list **)

let paint value off len xs =
  map (fun i ->
    if (&&) ((<=) off i) (Nat.ltb i (add off len))
    then value i
    else nth i xs 0) (seq 0 (length xs))

(** val enact : int -> int list -> op -> int list **)

let enact g xs = function
| Write (p, n) -> paint (tag g) p n xs
| Punch (p, n) -> paint (fun _ -> 0) p n xs
| _ -> xs

(** val plan : stage list **)

let plan =
  { setup = []; offset = (Stdlib.Int.succ 0); amount = (Stdlib.Int.succ
    (Stdlib.Int.succ 0)) } :: ({ setup = ((Write (0, (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))) :: (Sync :: [])); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Reserve (0,
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))))))) :: []); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Write
    ((Stdlib.Int.succ (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: (Sync :: [])); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Reserve
    ((Stdlib.Int.succ (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: []); offset = (Stdlib.Int.succ 0); amount = (Stdlib.Int.succ
    (Stdlib.Int.succ 0)) } :: ({ setup = ((Write (0, (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))) :: (Sync :: [])); offset = (Stdlib.Int.succ 0);
    amount = (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Write (0,
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))) :: (Sync :: ((Reserve
    ((Stdlib.Int.succ (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: []))); offset = (Stdlib.Int.succ 0); amount = (Stdlib.Int.succ
    (Stdlib.Int.succ 0)) } :: ({ setup = ((Reserve (0, (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))) :: []); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Reserve (0,
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))) :: ((Write ((Stdlib.Int.succ
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: (Sync :: []))); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ 0)) } :: ({ setup = ((Write
    ((Stdlib.Int.succ (Stdlib.Int.succ 0)), (Stdlib.Int.succ
    0))) :: (Sync :: [])); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))) } :: ({ setup =
    ((Reserve (0, (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0))))))) :: ((Write (0, (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))) :: ((Write ((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))), (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: (Sync :: ((Punch ((Stdlib.Int.succ (Stdlib.Int.succ 0)),
    (Stdlib.Int.succ 0))) :: []))))); offset = (Stdlib.Int.succ 0); amount =
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))) } :: ({ setup =
    ((Reserve (0, (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0))))))) :: ((Write ((Stdlib.Int.succ
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ 0))) :: (Sync :: []))); offset =
    (Stdlib.Int.succ 0); amount = (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))) } :: ({ setup = ((Reserve (0, (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))) :: ((Write (0, (Stdlib.Int.succ 0))) :: (Sync :: ((Write
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))), (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))) :: (Sync :: []))))); offset = (Stdlib.Int.succ 0);
    amount = (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))) } :: ({ setup = ((Write (0, (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))) :: (Sync :: [])); offset = 0; amount = (Stdlib.Int.succ
    (Stdlib.Int.succ 0)) } :: [])))))))))))))

(** val images :
    int -> int list -> stage list -> (int list * int list) list **)

let rec images g old = function
| [] -> []
| s :: rest ->
  let prepared = fold_left (enact g) s.setup (extend5 old) in
  let after = cut s.offset s.amount prepared in
  (prepared, after) :: (images (Stdlib.Int.succ g) after rest)

(** val expected : (int list * int list) list **)

let expected =
  images 0 [] plan

(** val matches :
    (int -> 'a1) -> ('a1 -> 'a1 -> bool) -> int list -> 'a1 list -> bool **)

let rec matches encode eq xs ys =
  match xs with
  | [] -> (match ys with
           | [] -> true
           | _ :: _ -> false)
  | x :: rest ->
    (match ys with
     | [] -> false
     | y :: more -> (&&) (eq (encode x) y) (matches encode eq rest more))
