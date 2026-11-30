use strict;
use warnings;
use Fcntl qw(:flock F_SETFD);
use Cwd qw(getcwd);

my ($mode, $token, @command) = @ARGV;
sub open_lock {
    my ($path) = @_;
    die "lock must not be a symlink: $path\n" if -l $path;
    open(my $file, '>>', $path) or die "open $path: $!\n";
    # Keep operation locks in descendants if this wrapper is interrupted.
    fcntl($file, F_SETFD, 0) or die "inherit $path: $!\n";
    return $file;
}
sub write_owner {
    my ($value) = @_;
    die "owner must not be a symlink\n" if -l '.deploy-owner';
    open(my $owner, '>', '.deploy-owner') or die "write owner: $!\n";
    print {$owner} $value or die "write owner: $!\n";
    close($owner) or die "close owner: $!\n";
}

if ($mode eq 'hold') {
    my $reservation = open_lock('.deploy-reservation');
    flock($reservation, LOCK_EX | LOCK_NB)
        or die "workspace locked: another deployment is active\n";
    my $operation = open_lock('.deploy-operation');
    flock($operation, LOCK_EX | LOCK_NB)
        or die "workspace locked: a remote operation is still running\n";
    for my $directory ('source', 'target') {
        die "$directory must be a real directory\n" if -l $directory;
        mkdir($directory) or die "create $directory: $!\n" unless -d $directory;
    }
    write_owner($token);
    flock($operation, LOCK_UN) or die "unlock operation: $!\n";
    $| = 1;
    print getcwd(), "\n" or die "report workspace: $!\n";
    # EOF releases the reservation, including when the coordinator dies.
    # Work on other SSH sessions retains its own OS lock until it exits.
    1 while <STDIN>;
    if (flock($operation, LOCK_EX | LOCK_NB)) {
        write_owner('');
    }
} elsif ($mode eq 'run') {
    my $operation = open_lock('.deploy-operation');
    flock($operation, LOCK_SH) or die "lock operation: $!\n";
    open(my $owner, '<', '.deploy-owner') or die "read owner: $!\n";
    my $current = do { local $/; <$owner> };
    close($owner) or die "close owner: $!\n";
    die "deployment session expired; refusing remote operation\n"
        unless defined($current) && $current eq $token;
    # The parent retains the lock even if a command closes extra descriptors.
    # Inheritance also protects descendants if the parent is killed.
    system(@command);
    die "start remote operation: $!\n" if $? == -1;
    exit(($? & 127) ? 128 + ($? & 127) : $? >> 8);
} else {
    die "unknown lock operation\n";
}
